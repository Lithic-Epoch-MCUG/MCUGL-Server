pub mod fabric;
pub mod fastmirror;
pub mod paper;
pub mod purpur;
pub mod vanilla;

use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::config::{CoreKind, GlobalConfig, ServerRecord};
use crate::http::{
    ExpectedChecksum, ProgressCallback, build_http_client, compute_file_sha256,
    download_file_with_checksum,
};
use crate::{CoreError, CoreResult};

pub const CORE_BACKUP_DIR_NAME: &str = ".core-backups";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreDownloadSource {
    FastMirror,
    Official,
}

impl FromStr for CoreDownloadSource {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "fastmirror" | "mirror" => Ok(Self::FastMirror),
            "official" | "upstream" => Ok(Self::Official),
            other => Err(CoreError::Config(format!(
                "不支持的核心下载源 '{other}'，可选值: fastmirror, official"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreDownloadSpec {
    pub kind: CoreKind,
    pub mc_version: String,
    pub build: String,
    pub download_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    pub filename: String,
    #[serde(default)]
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreUpdateCheck {
    pub kind: CoreKind,
    pub current_mc_version: String,
    pub current_build: String,
    pub current_sha256: String,
    pub latest_mc_version: String,
    pub latest_build: String,
    pub latest_sha256: Option<String>,
    pub update_available: bool,
    pub download_url: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreBackupMeta {
    pub kind: CoreKind,
    pub mc_version: String,
    pub build: String,
    pub sha256: String,
    pub backup_jar: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreUpdateResult {
    pub previous_build: String,
    pub new_mc_version: String,
    pub new_build: String,
    pub new_sha256: String,
    pub backup_jar: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreRollbackResult {
    pub restored_from: String,
    pub mc_version: String,
    pub build: String,
    pub sha256: String,
}

/// Resolve download URL & metadata for a server core.
/// Uses FastMirror (`https://www.fastmirror.net/`) by default with automatic fallback to official APIs.
pub async fn resolve_core_download(
    kind: CoreKind,
    mc_version: &str,
    build: &str,
    global_cfg: &GlobalConfig,
    source_override: Option<CoreDownloadSource>,
) -> CoreResult<CoreDownloadSpec> {
    if kind == CoreKind::Custom {
        return Err(CoreError::Config(
            "custom 核心不会自动下载，请手动放置 server.jar".to_string(),
        ));
    }

    let source = match source_override {
        Some(s) => s,
        None => CoreDownloadSource::from_str(&global_cfg.network.core_source)?,
    };

    let client = build_http_client(global_cfg)?;

    match source {
        CoreDownloadSource::FastMirror => {
            if fastmirror::fastmirror_core_name(kind).is_some() {
                match fastmirror::resolve_fastmirror(&client, kind, mc_version, build, global_cfg)
                    .await
                {
                    Ok(spec) => return Ok(spec),
                    Err(fm_err) => {
                        // Fall back to official upstream API for cores that have an official resolver.
                        if has_official_resolver(kind) {
                            warn!(
                                core = %kind,
                                mc = %mc_version,
                                error = %fm_err,
                                "FastMirror 查询失败，回退至官方上游 API"
                            );
                            return resolve_official(&client, kind, mc_version, build, global_cfg)
                                .await;
                        }
                        return Err(fm_err);
                    }
                }
            }
            resolve_official(&client, kind, mc_version, build, global_cfg).await
        }
        CoreDownloadSource::Official => {
            resolve_official(&client, kind, mc_version, build, global_cfg).await
        }
    }
}

fn has_official_resolver(kind: CoreKind) -> bool {
    matches!(
        kind,
        CoreKind::Paper | CoreKind::Vanilla | CoreKind::Purpur | CoreKind::Fabric
    )
}

async fn resolve_official(
    client: &reqwest::Client,
    kind: CoreKind,
    mc_version: &str,
    build: &str,
    global_cfg: &GlobalConfig,
) -> CoreResult<CoreDownloadSpec> {
    match kind {
        CoreKind::Paper => paper::resolve_paper(client, mc_version, build, global_cfg).await,
        CoreKind::Vanilla => vanilla::resolve_vanilla(client, mc_version).await,
        CoreKind::Purpur => purpur::resolve_purpur(client, mc_version, build, global_cfg).await,
        CoreKind::Fabric => fabric::resolve_fabric(client, mc_version, build, global_cfg).await,
        CoreKind::Custom => Err(CoreError::Config(
            "custom 核心不会自动下载，请手动放置 server.jar".to_string(),
        )),
        other => Err(CoreError::Config(format!(
            "核心 '{other}' 仅支持通过 FastMirror 下载（请使用 `--source fastmirror`）"
        ))),
    }
}

/// Download a resolved core jar to `dest_jar`, verifying SHA256 or SHA1 if provided,
/// and always returning the computed SHA256 digest.
pub async fn download_core_jar(
    spec: &CoreDownloadSpec,
    dest_jar: &Path,
    global_cfg: &GlobalConfig,
    on_progress: Option<ProgressCallback<'_>>,
) -> CoreResult<String> {
    let client = build_http_client(global_cfg)?;
    let expected = if let Some(ref s256) = spec.sha256 {
        ExpectedChecksum::Sha256(s256)
    } else if let Some(ref s1) = spec.sha1 {
        ExpectedChecksum::Sha1(s1)
    } else {
        ExpectedChecksum::None
    };

    download_file_with_checksum(
        &client,
        &spec.download_url,
        dest_jar,
        expected,
        3,
        on_progress,
    )
    .await
}

/// Check if a newer build is available for the server's current core & MC version.
pub async fn check_core_update(
    record: &ServerRecord,
    target_mc: Option<&str>,
    global_cfg: &GlobalConfig,
    source_override: Option<CoreDownloadSource>,
) -> CoreResult<CoreUpdateCheck> {
    let mc = target_mc.unwrap_or(&record.config.core.mc_version);
    let spec = resolve_core_download(
        record.config.core.kind,
        mc,
        "latest",
        global_cfg,
        source_override,
    )
    .await?;

    let update_available = spec.mc_version != record.config.core.mc_version
        || spec.build != record.config.core.build
        || spec.sha256.as_deref().is_some_and(|s| {
            !record.config.core.sha256.is_empty() && s != record.config.core.sha256
        });

    Ok(CoreUpdateCheck {
        kind: record.config.core.kind,
        current_mc_version: record.config.core.mc_version.clone(),
        current_build: record.config.core.build.clone(),
        current_sha256: record.config.core.sha256.clone(),
        latest_mc_version: spec.mc_version,
        latest_build: spec.build,
        latest_sha256: spec.sha256,
        update_available,
        download_url: spec.download_url,
        source: spec.source,
    })
}

/// Download and swap in a new core jar, saving the old jar into `.core-backups/` for rollback.
pub async fn update_core(
    record: &mut ServerRecord,
    target_mc: Option<&str>,
    target_build: Option<&str>,
    global_cfg: &GlobalConfig,
    source_override: Option<CoreDownloadSource>,
    on_progress: Option<ProgressCallback<'_>>,
) -> CoreResult<CoreUpdateResult> {
    let mc = target_mc.unwrap_or(&record.config.core.mc_version);
    let build = target_build.unwrap_or("latest");
    let spec = resolve_core_download(
        record.config.core.kind,
        mc,
        build,
        global_cfg,
        source_override,
    )
    .await?;

    let workdir = record.workdir();
    let jar_path = workdir.join(&record.config.core.jar);
    let tmp_new = workdir.join(format!(
        ".{}.new.{}",
        record.config.core.jar,
        std::process::id()
    ));

    let new_sha256 = download_core_jar(&spec, &tmp_new, global_cfg, on_progress).await?;

    let backup_jar = if jar_path.exists() {
        Some(backup_existing_core_jar(&workdir, &jar_path, record)?)
    } else {
        None
    };

    if let Err(err) = fs::rename(&tmp_new, &jar_path) {
        let _ = fs::remove_file(&tmp_new);
        return Err(CoreError::Io(err));
    }

    let previous_build = record.config.core.build.clone();
    record.config.core.mc_version = spec.mc_version.clone();
    record.config.core.build = spec.build.clone();
    record.config.core.sha256 = new_sha256.clone();
    record.config.save_to_dir(&record.dir)?;

    Ok(CoreUpdateResult {
        previous_build,
        new_mc_version: spec.mc_version,
        new_build: spec.build,
        new_sha256,
        backup_jar,
        source: spec.source,
    })
}

/// Move the current jar into `.core-backups/` along with a JSON metadata sidecar.
pub fn backup_existing_core_jar(
    workdir: &Path,
    jar_path: &Path,
    record: &ServerRecord,
) -> CoreResult<String> {
    let backup_dir = workdir.join(CORE_BACKUP_DIR_NAME);
    fs::create_dir_all(&backup_dir)?;

    let ts = Utc::now().format("%Y%m%d-%H%M%S");
    let safe_build: String = record
        .config
        .core
        .build
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let backup_name = format!(
        "{}-{}-{}-{}.jar",
        ts, record.config.core.kind, record.config.core.mc_version, safe_build
    );
    let backup_path = backup_dir.join(&backup_name);
    let old_sha = if record.config.core.sha256.is_empty() {
        compute_file_sha256(jar_path)?
    } else {
        record.config.core.sha256.clone()
    };

    fs::rename(jar_path, &backup_path)?;

    let meta = CoreBackupMeta {
        kind: record.config.core.kind,
        mc_version: record.config.core.mc_version.clone(),
        build: record.config.core.build.clone(),
        sha256: old_sha,
        backup_jar: backup_name.clone(),
        created_at: Utc::now().to_rfc3339(),
    };
    let meta_path = backup_dir.join(format!("{backup_name}.json"));
    fs::write(meta_path, serde_json::to_string_pretty(&meta).unwrap())?;

    Ok(backup_name)
}

/// Roll back the server's core jar to the most recent (or specified) entry in `.core-backups/`.
pub fn rollback_core(
    record: &mut ServerRecord,
    backup_name: Option<&str>,
) -> CoreResult<CoreRollbackResult> {
    let workdir = record.workdir();
    let backup_dir = workdir.join(CORE_BACKUP_DIR_NAME);
    if !backup_dir.exists() {
        return Err(CoreError::Config(
            "未找到 .core-backups 目录，尚无历史核心版本可供回滚".to_string(),
        ));
    }

    let target_backup: PathBuf = match backup_name {
        Some(name) => {
            if name.contains("..") {
                return Err(CoreError::Config("备份文件名非法".to_string()));
            }
            let p = backup_dir.join(name);
            if !p.is_file() {
                return Err(CoreError::Config(format!(
                    "指定的历史核心不存在: {}",
                    p.display()
                )));
            }
            p
        }
        None => {
            let mut jars: Vec<PathBuf> = fs::read_dir(&backup_dir)?
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "jar"))
                .collect();
            jars.sort();
            jars.pop()
                .ok_or_else(|| CoreError::Config("没有可用的历史核心 jar 可供回滚".to_string()))?
        }
    };

    let restored_filename = target_backup
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();

    let meta_path = backup_dir.join(format!("{restored_filename}.json"));
    let meta: Option<CoreBackupMeta> = fs::read_to_string(&meta_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let dest_jar = workdir.join(&record.config.core.jar);
    let tmp_restore = workdir.join(format!(
        ".{}.rollback.{}",
        record.config.core.jar,
        std::process::id()
    ));
    fs::copy(&target_backup, &tmp_restore)?;
    let actual_sha = compute_file_sha256(&tmp_restore)?;
    if let Some(ref m) = meta
        && !m.sha256.is_empty()
        && m.sha256 != actual_sha
    {
        let _ = fs::remove_file(&tmp_restore);
        return Err(CoreError::ChecksumMismatch {
            file: restored_filename,
            expected: m.sha256.clone(),
            actual: actual_sha,
        });
    }

    fs::rename(&tmp_restore, &dest_jar)?;

    if let Some(m) = meta {
        record.config.core.mc_version = m.mc_version;
        record.config.core.build = m.build;
    }
    record.config.core.sha256 = actual_sha.clone();
    record.config.save_to_dir(&record.dir)?;

    Ok(CoreRollbackResult {
        restored_from: restored_filename,
        mc_version: record.config.core.mc_version.clone(),
        build: record.config.core.build.clone(),
        sha256: actual_sha,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ServerConfig;
    use tempfile::TempDir;

    #[test]
    fn test_core_backup_and_rollback() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("srv");
        fs::create_dir_all(&dir).unwrap();

        let mut cfg = ServerConfig::new_default("srv", CoreKind::Paper, "1.21.4", "1G", "2G", true);
        cfg.core.build = "100".to_string();
        let jar = dir.join("server.jar");
        fs::write(&jar, b"old-jar-v100").unwrap();
        cfg.core.sha256 = compute_file_sha256(&jar).unwrap();
        cfg.save_to_dir(&dir).unwrap();

        let mut rec = ServerRecord {
            name: "srv".into(),
            dir: dir.clone(),
            config: cfg,
        };

        let backed = backup_existing_core_jar(&dir, &jar, &rec).unwrap();
        assert!(dir.join(CORE_BACKUP_DIR_NAME).join(&backed).exists());

        // Simulate updated jar v105
        fs::write(&jar, b"new-jar-v105").unwrap();
        rec.config.core.build = "105".to_string();
        rec.config.core.sha256 = compute_file_sha256(&jar).unwrap();
        rec.config.save_to_dir(&dir).unwrap();

        // Rollback should restore v100 bytes and build metadata
        let res = rollback_core(&mut rec, None).unwrap();
        assert_eq!(res.build, "100");
        assert_eq!(fs::read(&jar).unwrap(), b"old-jar-v100");
    }
}
