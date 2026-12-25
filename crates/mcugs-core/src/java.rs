use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;

use flate2::read::GzDecoder;
use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tar::Archive;
use tracing::warn;

use crate::config::{GlobalConfig, ServerConfig};
use crate::http::{ProgressCallback, build_http_client, download_file_verified};
use crate::paths::McugsPaths;
use crate::{CoreError, CoreResult};

const DEFAULT_ADOPTIUM_API: &str = "https://api.adoptium.net/v3";
const DEFAULT_TUNA_ADOPTIUM_MIRROR: &str = "https://mirrors.tuna.tsinghua.edu.cn/Adoptium";
const DEFAULT_AZUL_API: &str = "https://api.azul.com/metadata/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JavaDownloadSource {
    Auto,
    Adoptium,
    Tuna,
    Zulu,
}

impl FromStr for JavaDownloadSource {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "adoptium" | "temurin" => Ok(Self::Adoptium),
            "tuna" | "tsinghua" => Ok(Self::Tuna),
            "zulu" | "azul" => Ok(Self::Zulu),
            other => Err(CoreError::Config(format!(
                "不支持的 Java 下载源 '{other}'，可选值: auto, tuna, zulu, adoptium"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JavaInstallation {
    pub major: u32,
    pub version_string: String,
    pub binary: PathBuf,
    pub managed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

#[derive(Debug, Clone)]
struct ResolvedJdkAsset {
    provider: String,
    version_string: String,
    filename: String,
    download_url: String,
    sha256: Option<String>,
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

#[derive(Debug, Deserialize)]
struct AzulPackageSummary {
    package_uuid: String,
    name: String,
    download_url: String,
    java_version: Vec<u32>,
}

#[derive(Debug, Deserialize)]
struct AzulPackageDetail {
    download_url: String,
    name: String,
    #[serde(default)]
    sha256_hash: Option<String>,
    java_version: Vec<u32>,
}

/// Detect Linux CPU architecture string expected by Adoptium / TUNA.
pub fn adoptium_arch() -> CoreResult<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Ok("x64"),
        "aarch64" => Ok("aarch64"),
        other => Err(CoreError::Other(format!(
            "不支持的 CPU 架构 '{other}'，自动安装仅支持 x86_64 / aarch64"
        ))),
    }
}

fn azul_arch() -> CoreResult<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Ok("x86_64"),
        "aarch64" => Ok("aarch64"),
        other => Err(CoreError::Other(format!(
            "不支持的 CPU 架构 '{other}'，自动安装仅支持 x86_64 / aarch64"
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
                    provider: None,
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
                provider: None,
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

/// Download and install a Linux JDK of the given major version into `$MCUGS_HOME/runtimes/java-<major>`.
/// Supports automatic fallback across TUNA Adoptium mirror, Azul Zulu (SHA256 verified), and Adoptium API.
pub async fn install_java(
    major: u32,
    paths: &McugsPaths,
    global_cfg: &GlobalConfig,
    source_override: Option<JavaDownloadSource>,
    on_progress: Option<ProgressCallback<'_>>,
) -> CoreResult<JavaInstallation> {
    paths.ensure_base_dirs()?;
    let client = build_http_client(global_cfg)?;

    let source = match source_override {
        Some(s) => s,
        None => JavaDownloadSource::from_str(&global_cfg.network.java_source)?,
    };

    let asset = resolve_jdk_asset(&client, major, source, global_cfg).await?;

    let tmp_dir = tempfile::tempdir()?;
    let archive_path = tmp_dir.path().join(&asset.filename);

    download_file_verified(
        &client,
        &asset.download_url,
        &archive_path,
        asset.sha256.as_deref(),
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

    let archive_clone = archive_path.clone();
    let staging_clone = staging_dir.clone();
    tokio::task::spawn_blocking(move || extract_tar_gz(&archive_clone, &staging_clone))
        .await
        .map_err(|e| CoreError::Other(format!("解压任务异常: {e}")))??;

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

    let probed_ver = probe_java_version(&bin)
        .map(|(_, v)| v)
        .unwrap_or(asset.version_string);

    Ok(JavaInstallation {
        major,
        version_string: probed_ver,
        binary: bin,
        managed: true,
        provider: Some(asset.provider),
    })
}

async fn resolve_jdk_asset(
    client: &Client,
    major: u32,
    source: JavaDownloadSource,
    global_cfg: &GlobalConfig,
) -> CoreResult<ResolvedJdkAsset> {
    match source {
        JavaDownloadSource::Adoptium => resolve_adoptium_api(client, major, global_cfg).await,
        JavaDownloadSource::Tuna => resolve_tuna_adoptium(client, major, global_cfg).await,
        JavaDownloadSource::Zulu => resolve_azul_zulu(client, major, global_cfg).await,
        JavaDownloadSource::Auto => {
            let mut errors = Vec::new();

            // If user configured a custom adoptium_api mirror, try it first.
            if !global_cfg.network.adoptium_api.trim().is_empty() {
                match resolve_adoptium_api(client, major, global_cfg).await {
                    Ok(asset) => return Ok(asset),
                    Err(e) => {
                        warn!(error = %e, "自定义 Adoptium 源不可用，尝试备用镜像");
                        errors.push(format!("adoptium: {e}"));
                    }
                }
            }

            // 1. Tsinghua TUNA Adoptium mirror (Eclipse Temurin, fast in China, immune to Adoptium API 403)
            match resolve_tuna_adoptium(client, major, global_cfg).await {
                Ok(asset) => return Ok(asset),
                Err(e) => {
                    warn!(error = %e, "清华 TUNA Adoptium 镜像不可用，回退到 Azul Zulu");
                    errors.push(format!("tuna: {e}"));
                }
            }

            // 2. Azul Zulu Metadata API (global CDN + official SHA256 verification)
            match resolve_azul_zulu(client, major, global_cfg).await {
                Ok(asset) => return Ok(asset),
                Err(e) => {
                    warn!(error = %e, "Azul Zulu API 不可用，回退到 Adoptium 官方 API");
                    errors.push(format!("zulu: {e}"));
                }
            }

            // 3. Adoptium official API
            if global_cfg.network.adoptium_api.trim().is_empty() {
                match resolve_adoptium_api(client, major, global_cfg).await {
                    Ok(asset) => return Ok(asset),
                    Err(e) => errors.push(format!("adoptium: {e}")),
                }
            }

            Err(CoreError::Network(format!(
                "所有 JDK 下载源均失败 ({})",
                errors.join("; ")
            )))
        }
    }
}

async fn resolve_adoptium_api(
    client: &Client,
    major: u32,
    global_cfg: &GlobalConfig,
) -> CoreResult<ResolvedJdkAsset> {
    let arch = adoptium_arch()?;
    let base = if global_cfg.network.adoptium_api.trim().is_empty() {
        DEFAULT_ADOPTIUM_API
    } else {
        global_cfg.network.adoptium_api.trim_end_matches('/')
    };

    let api_url = format!(
        "{base}/assets/latest/{major}/hotspot?architecture={arch}&image_type=jdk&os=linux&vendor=eclipse"
    );

    let resp = client
        .get(&api_url)
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("查询 Adoptium API 失败: {e}")))?;

    if !resp.status().is_success() {
        return Err(CoreError::Network(format!(
            "Adoptium API 返回 HTTP {}",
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
        .ok_or_else(|| CoreError::Network(format!("Adoptium 未找到 Java {major} ({arch})")))?;

    Ok(ResolvedJdkAsset {
        provider: "Adoptium Temurin".to_string(),
        version_string: asset.version.semver,
        filename: asset.binary.package.name,
        download_url: asset.binary.package.link,
        sha256: Some(asset.binary.package.checksum),
    })
}

async fn resolve_tuna_adoptium(
    client: &Client,
    major: u32,
    global_cfg: &GlobalConfig,
) -> CoreResult<ResolvedJdkAsset> {
    let arch = adoptium_arch()?;
    let base = if global_cfg.network.tuna_adoptium_mirror.trim().is_empty() {
        DEFAULT_TUNA_ADOPTIUM_MIRROR
    } else {
        global_cfg
            .network
            .tuna_adoptium_mirror
            .trim_end_matches('/')
    };

    let dir_url = format!("{base}/{major}/jdk/{arch}/linux/");
    let resp = client
        .get(&dir_url)
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("请求 TUNA Adoptium 镜像失败: {e}")))?;

    if !resp.status().is_success() {
        return Err(CoreError::Network(format!(
            "TUNA Adoptium 镜像返回 HTTP {} ({dir_url})",
            resp.status()
        )));
    }

    let html = resp
        .text()
        .await
        .map_err(|e| CoreError::Network(format!("读取 TUNA 目录页失败: {e}")))?;

    let filename = parse_tuna_jdk_tarball(&html, major, arch).ok_or_else(|| {
        CoreError::Network(format!(
            "未在 TUNA 镜像 {dir_url} 中找到 Java {major} ({arch}) Linux JDK 归档"
        ))
    })?;

    // Check if a .sha256.txt sidecar is also published alongside the tarball.
    let sha256_url = format!("{dir_url}{filename}.sha256.txt");
    let sha256 = match client.get(&sha256_url).send().await {
        Ok(r) if r.status().is_success() => r
            .text()
            .await
            .ok()
            .and_then(|t| t.split_whitespace().next().map(String::from))
            .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit())),
        _ => None,
    };

    let ver =
        extract_version_from_temurin_filename(&filename).unwrap_or_else(|| format!("{major}"));

    Ok(ResolvedJdkAsset {
        provider: "TUNA Adoptium Temurin".to_string(),
        version_string: ver,
        download_url: format!("{dir_url}{filename}"),
        filename,
        sha256,
    })
}

fn parse_tuna_jdk_tarball(html: &str, major: u32, arch: &str) -> Option<String> {
    let pattern =
        format!(r#"href="([^"]*OpenJDK{major}U-jdk_{arch}_linux_hotspot_[^"]+\.tar\.gz)""#);
    let re = Regex::new(&pattern).ok()?;
    let mut matches: Vec<String> = re
        .captures_iter(html)
        .filter_map(|cap| cap.get(1).map(|m| m.as_str().to_string()))
        .map(|href| href.rsplit('/').next().unwrap_or(&href).to_string())
        .collect();
    matches.sort();
    matches.dedup();
    matches.pop()
}

fn extract_version_from_temurin_filename(filename: &str) -> Option<String> {
    let after = filename.split("_hotspot_").nth(1)?;
    let ver = after.strip_suffix(".tar.gz").unwrap_or(after);
    Some(ver.replace('_', "+"))
}

async fn resolve_azul_zulu(
    client: &Client,
    major: u32,
    global_cfg: &GlobalConfig,
) -> CoreResult<ResolvedJdkAsset> {
    let arch = azul_arch()?;
    let base = if global_cfg.network.azul_api.trim().is_empty() {
        DEFAULT_AZUL_API
    } else {
        global_cfg.network.azul_api.trim_end_matches('/')
    };

    let list_url = format!(
        "{base}/zulu/packages?java_version={major}&os=linux&arch={arch}&java_package_type=jdk&archive_type=tar.gz&release_status=ga&availability_types=ca&javafx_bundled=false&crac_supported=false&latest=true&page_size=10"
    );

    let resp = client
        .get(&list_url)
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("查询 Azul Zulu API 失败: {e}")))?;

    if !resp.status().is_success() {
        return Err(CoreError::Network(format!(
            "Azul Zulu API 返回 HTTP {}",
            resp.status()
        )));
    }

    let pkgs: Vec<AzulPackageSummary> = resp
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("解析 Azul Zulu 包列表失败: {e}")))?;

    // Prefer standard glibc build unless running on a musl-only Linux distro (e.g. Alpine).
    let is_alpine = Path::new("/etc/alpine-release").exists();
    let selected = pkgs
        .iter()
        .find(|p| {
            let is_musl = p.name.contains("musl");
            if is_alpine { is_musl } else { !is_musl }
        })
        .or_else(|| pkgs.first())
        .ok_or_else(|| CoreError::Network(format!("Azul Zulu 未找到 Java {major} ({arch})")))?;

    // Fetch detail endpoint to retrieve the official sha256_hash.
    let detail_url = format!("{base}/zulu/packages/{}", selected.package_uuid);
    let detail: Option<AzulPackageDetail> = match client.get(&detail_url).send().await {
        Ok(r) if r.status().is_success() => r.json().await.ok(),
        _ => None,
    };

    let (download_url, filename, sha256, ver_vec) = match detail {
        Some(d) => (d.download_url, d.name, d.sha256_hash, d.java_version),
        None => (
            selected.download_url.clone(),
            selected.name.clone(),
            None,
            selected.java_version.clone(),
        ),
    };

    let version_string = ver_vec
        .iter()
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(".");

    Ok(ResolvedJdkAsset {
        provider: "Azul Zulu".to_string(),
        version_string,
        filename,
        download_url,
        sha256,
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

    #[test]
    fn test_parse_tuna_jdk_tarball() {
        let html = r#"<a href="OpenJDK21U-jdk_x64_linux_hotspot_21.0.13.1_2.tar.gz">pkg</a>"#;
        let file = parse_tuna_jdk_tarball(html, 21, "x64").unwrap();
        assert_eq!(file, "OpenJDK21U-jdk_x64_linux_hotspot_21.0.13.1_2.tar.gz");
        assert_eq!(
            extract_version_from_temurin_filename(&file),
            Some("21.0.13.1+2".to_string())
        );
    }
}
