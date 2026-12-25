pub mod fabric;
pub mod paper;
pub mod purpur;
pub mod vanilla;

use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::config::{CoreKind, GlobalConfig, ServerRecord};
use crate::http::{
    ProgressCallback, build_http_client, compute_file_sha256, download_file_verified,
};
use crate::{CoreError, CoreResult};

pub const CORE_BACKUP_DIR_NAME: &str = ".core-backups";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreDownloadSpec {
    pub kind: CoreKind,
    pub mc_version: String,
    pub build: String,
    pub download_url: String,
    pub sha256: Option<String>,
    pub filename: String,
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreRollbackResult {
    pub restored_from: String,
    pub mc_version: String,
    pub build: String,
    pub sha256: String,
}

/// Resolve download URL & metadata for a server core.
pub async fn resolve_core_download(
    kind: CoreKind,
    mc_version: &str,
    build: &str,
    global_cfg: &GlobalConfig,
) -> CoreResult<CoreDownloadSpec> {
    let client = build_http_client(global_cfg)?;
    match kind {
        CoreKind::Paper => paper::resolve_paper(&client, mc_version, build, global_cfg).await,
        CoreKind::Vanilla => vanilla::resolve_vanilla(&client, mc_version).await,
        CoreKind::Purpur => purpur::resolve_purpur(&client, mc_version, build, global_cfg).await,
        CoreKind::Fabric => fabric::resolve_fabric(&client, mc_version, build, global_cfg).await,
        CoreKind::Custom => Err(CoreError::Config(
            "custom 核心不会自动下载，请手动放置 server.jar".to_string(),
        )),
        CoreKind::Neoforge => Err(CoreError::Config(
            "neoforge 请使用官方安装器生成服务端后以 custom 模式托管".to_string(),
        )),
    }
}

/// Download a resolved core jar to `dest_jar`, verifying SHA256 if provided.
pub async fn download_core_jar(
    spec: &CoreDownloadSpec,
    dest_jar: &Path,
    global_cfg: &GlobalConfig,
    on_progress: Option<ProgressCallback<'_>>,
) -> CoreResult<String> {
    let client = build_http_client(global_cfg)?;
    download_file_verified(
        &client,
        &spec.download_url,
        dest_jar,
        spec.sha256.as_deref(),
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
) -> CoreResult<CoreUpdateCheck> {
    let mc = target_mc.unwrap_or(&record.config.core.mc_version);
    let spec = resolve_core_download(record.config.core.kind, mc, "latest", global_cfg).await?;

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
    })
}

/// Download and swap in a new core jar, saving the old jar into `.core-backups/` for rollback.
pub async fn update_core(
    record: &mut ServerRecord,
    target_mc: Option<&str>,
    target_build: Option<&str>,
    global_cfg: &GlobalConfig,
    on_progress: Option<ProgressCallback<'_>>,
) -> CoreResult<CoreUpdateResult> {
    let mc = target_mc.unwrap_or(&record.config.core.mc_version);
    let build = target_build.unwrap_or("latest");
    let spec = resolve_core_download(record.config.core.kind, mc, build, global_cfg).await?;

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
