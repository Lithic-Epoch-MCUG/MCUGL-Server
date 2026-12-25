use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use tar::Archive;

use crate::config::{GlobalConfig, ServerConfig};
use crate::http::{ProgressCallback, build_http_client, download_file_verified};
use crate::paths::McugsPaths;
use crate::{CoreError, CoreResult};

const DEFAULT_ADOPTIUM_API: &str = "https://api.adoptium.net/v3";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JavaInstallation {
    pub major: u32,
    pub version_string: String,
    pub binary: PathBuf,
    pub managed: bool,
}

#[derive(Debug, Deserialize)]
struct AdoptiumAsset {
    binary: AdoptiumBinary,
    version: AdoptiumVersion,
}

#[derive(Debug, Deserialize)]
struct AdoptiumBinary {
    package: AdoptiumPackage,
}

#[derive(Debug, Deserialize)]
struct AdoptiumPackage {
    link: String,
    checksum: String,
    name: String,
}

#[derive(Debug, Deserialize)]
struct AdoptiumVersion {
    semver: String,
}

/// Detect Linux CPU architecture string expected by Adoptium API.
pub fn adoptium_arch() -> CoreResult<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Ok("x64"),
        "aarch64" => Ok("aarch64"),
        other => Err(CoreError::Other(format!(
            "不支持的 CPU 架构 '{other}'，Adoptium 自动安装仅支持 x86_64 / aarch64"
        ))),
    }
}

/// Discover all managed and system Java installations.
pub fn list_java_installations(paths: &McugsPaths) -> Vec<JavaInstallation> {
    let mut found = Vec::new();

    // 1. Managed runtimes under $MCUGS_HOME/runtimes/java-<major>
    let runtimes_dir = paths.runtimes_dir();
    if let Ok(entries) = fs::read_dir(&runtimes_dir) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            if let Some(bin) = find_java_binary_in_dir(&dir)
                && let Some((major, ver)) = probe_java_version(&bin)
            {
                found.push(JavaInstallation {
                    major,
                    version_string: ver,
                    binary: bin,
                    managed: true,
                });
            }
        }
    }

    // 2. System candidates: JAVA_HOME, PATH, /usr/lib/jvm/*
    let mut system_bins: Vec<PathBuf> = Vec::new();
    if let Some(java_home) = env::var_os("JAVA_HOME") {
        let bin = PathBuf::from(java_home).join("bin/java");
        if bin.is_file() {
            system_bins.push(bin);
        }
    }
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let bin = dir.join("java");
            if bin.is_file() {
                system_bins.push(bin);
            }
        }
    }
    if let Ok(entries) = fs::read_dir("/usr/lib/jvm") {
        for entry in entries.flatten() {
            let bin = entry.path().join("bin/java");
            if bin.is_file() {
                system_bins.push(bin);
            }
        }
    }

    let mut seen_canonical = Vec::new();
    for inst in &found {
        if let Ok(c) = fs::canonicalize(&inst.binary) {
            seen_canonical.push(c);
        }
    }

    for bin in system_bins {
        let canonical = fs::canonicalize(&bin).unwrap_or_else(|_| bin.clone());
        if seen_canonical.contains(&canonical) {
            continue;
        }
        if let Some((major, ver)) = probe_java_version(&bin) {
            seen_canonical.push(canonical);
            found.push(JavaInstallation {
                major,
                version_string: ver,
                binary: bin,
                managed: false,
            });
        }
    }

    found.sort_by(|a, b| b.managed.cmp(&a.managed).then(b.major.cmp(&a.major)));
    found
}

/// Resolve the Java binary to launch a server with.
pub fn resolve_java_binary(cfg: &ServerConfig, paths: &McugsPaths) -> CoreResult<PathBuf> {
    if !cfg.java.binary.trim().is_empty() {
        let explicit = PathBuf::from(cfg.java.binary.trim());
        if explicit.exists() {
            return Ok(explicit);
        }
        return Err(CoreError::Config(format!(
            "指定的 java.binary 不存在: {}",
            explicit.display()
        )));
    }

    // Prefer managed runtime matching exact major version.
    let managed_dir = paths.java_runtime_dir(cfg.java.version);
    if let Some(bin) = find_java_binary_in_dir(&managed_dir) {
        return Ok(bin);
    }

    // Fallback to any installed Java matching exact major, then >= major.
    let all = list_java_installations(paths);
    if let Some(exact) = all.iter().find(|j| j.major == cfg.java.version) {
        return Ok(exact.binary.clone());
    }
    if let Some(newer) = all.iter().find(|j| j.major >= cfg.java.version) {
        return Ok(newer.binary.clone());
    }

    Err(CoreError::Config(format!(
        "未找到可用的 Java {} 运行时，请运行 `mcugs java install {}` 安装",
        cfg.java.version, cfg.java.version
    )))
}

/// Download and install Temurin/Adoptium JDK of the given major version into `$MCUGS_HOME/runtimes/java-<major>`.
pub async fn install_java(
    major: u32,
    paths: &McugsPaths,
    global_cfg: &GlobalConfig,
    on_progress: Option<ProgressCallback<'_>>,
) -> CoreResult<JavaInstallation> {
    paths.ensure_base_dirs()?;
    let arch = adoptium_arch()?;
    let base = if global_cfg.network.adoptium_api.trim().is_empty() {
        DEFAULT_ADOPTIUM_API
    } else {
        global_cfg.network.adoptium_api.trim_end_matches('/')
    };

    let api_url = format!(
        "{base}/assets/latest/{major}/hotspot?architecture={arch}&image_type=jdk&os=linux&vendor=eclipse"
    );

    let client = build_http_client(global_cfg)?;
    let resp = client
        .get(&api_url)
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("查询 Adoptium API 失败: {e}")))?;

    if !resp.status().is_success() {
        return Err(CoreError::Network(format!(
            "Adoptium API 返回 HTTP {}，请检查 Java 主版本号 ({major}) 是否有效",
            resp.status()
        )));
    }

    let assets: Vec<AdoptiumAsset> = resp
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("解析 Adoptium 响应失败: {e}")))?;

    let asset = assets
        .into_iter()
        .next()
        .ok_or_else(|| CoreError::Network(format!("未找到 Java {major} ({arch}) 的 Linux JDK")))?;

    let tmp_dir = tempfile::tempdir()?;
    let archive_path = tmp_dir.path().join(&asset.binary.package.name);

    download_file_verified(
        &client,
        &asset.binary.package.link,
        &archive_path,
        Some(&asset.binary.package.checksum),
        3,
        on_progress,
    )
    .await?;

    let target_dir = paths.java_runtime_dir(major);
    let staging_dir = paths
        .runtimes_dir()
        .join(format!(".java-{major}-staging-{}", std::process::id()));
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    fs::create_dir_all(&staging_dir)?;

    // Extract tar.gz in a blocking task.
    let archive_clone = archive_path.clone();
    let staging_clone = staging_dir.clone();
    tokio::task::spawn_blocking(move || extract_tar_gz(&archive_clone, &staging_clone))
        .await
        .map_err(|e| CoreError::Other(format!("解压任务异常: {e}")))??;

    // Flatten top-level jdk-* directory if present.
    let extracted_root = single_subdir(&staging_dir).unwrap_or_else(|| staging_dir.clone());
    if target_dir.exists() {
        fs::remove_dir_all(&target_dir)?;
    }
    fs::rename(&extracted_root, &target_dir)?;
    let _ = fs::remove_dir_all(&staging_dir);

    let bin = find_java_binary_in_dir(&target_dir).ok_or_else(|| {
        CoreError::Other(format!(
            "解压后未在 {} 中找到 bin/java",
            target_dir.display()
        ))
    })?;

    Ok(JavaInstallation {
        major,
        version_string: asset.version.semver,
        binary: bin,
        managed: true,
    })
}

fn extract_tar_gz(archive_path: &Path, dest: &Path) -> CoreResult<()> {
    let file = fs::File::open(archive_path)?;
    let gz = GzDecoder::new(file);
    let mut archive = Archive::new(gz);
    archive
        .unpack(dest)
        .map_err(|e| CoreError::Other(format!("解压 JDK 归档失败: {e}")))?;
    Ok(())
}

fn single_subdir(dir: &Path) -> Option<PathBuf> {
    let mut entries = fs::read_dir(dir).ok()?.flatten().collect::<Vec<_>>();
    if entries.len() == 1 && entries[0].path().is_dir() {
        Some(entries.pop().unwrap().path())
    } else {
        None
    }
}

pub fn find_java_binary_in_dir(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join("bin/java");
    if direct.is_file() {
        return Some(direct);
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let nested = entry.path().join("bin/java");
            if nested.is_file() {
                return Some(nested);
            }
        }
    }
    None
}

/// Run `<java> -version` and extract `(major_version, full_version_string)`.
pub fn probe_java_version(binary: &Path) -> Option<(u32, String)> {
    let output = Command::new(binary).arg("-version").output().ok()?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    parse_java_version_output(&combined)
}

pub fn parse_java_version_output(output: &str) -> Option<(u32, String)> {
    let first_quoted = output.lines().find_map(|line| {
        let start = line.find('"')?;
        let rest = &line[start + 1..];
        let end = rest.find('"')?;
        Some(rest[..end].to_string())
    })?;

    let major = if let Some(rest) = first_quoted.strip_prefix("1.") {
        rest.split('.').next()?.parse::<u32>().ok()?
    } else {
        first_quoted
            .split(['.', '-', '_', '+'])
            .next()?
            .parse::<u32>()
            .ok()?
    };

    Some((major, first_quoted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_java_version_output() {
        let out21 = r#"openjdk version "21.0.5" 2024-10-15 LTS
OpenJDK Runtime Environment Temurin-21.0.5+11 (build 21.0.5+11-LTS)"#;
        assert_eq!(
            parse_java_version_output(out21),
            Some((21, "21.0.5".to_string()))
        );

        let out8 = r#"openjdk version "1.8.0_432""#;
        assert_eq!(
            parse_java_version_output(out8),
            Some((8, "1.8.0_432".to_string()))
        );
    }
}
