pub mod modrinth;

use std::fs;

use serde::{Deserialize, Serialize};

use crate::config::{CoreKind, GlobalConfig, ModEntry, ServerRecord};
use crate::http::{ProgressCallback, build_http_client, download_file_verified};
use crate::{CoreError, CoreResult};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModSearchHit {
    pub project_id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub downloads: u64,
    pub project_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModInstallResult {
    pub project: String,
    pub version_id: String,
    pub version_number: String,
    pub filename: String,
    pub sha256: String,
    pub target_dir: String,
}

/// Map a server `CoreKind` to compatible Modrinth loader identifiers.
pub fn modrinth_loaders_for_core(kind: CoreKind) -> Vec<&'static str> {
    match kind {
        CoreKind::Paper | CoreKind::Leaves => vec!["paper", "spigot", "bukkit"],
        CoreKind::Purpur => vec!["purpur", "paper", "spigot", "bukkit"],
        CoreKind::Folia => vec!["folia", "paper"],
        CoreKind::Fabric => vec!["fabric"],
        CoreKind::Forge | CoreKind::Arclight => vec!["forge"],
        CoreKind::Neoforge => vec!["neoforge"],
        CoreKind::Vanilla | CoreKind::Custom => Vec::new(),
    }
}

pub async fn search_mods(
    query: &str,
    core_kind: Option<CoreKind>,
    mc_version: Option<&str>,
    limit: usize,
    global_cfg: &GlobalConfig,
) -> CoreResult<Vec<ModSearchHit>> {
    let client = build_http_client(global_cfg)?;
    modrinth::search(&client, query, core_kind, mc_version, limit, global_cfg).await
}

pub async fn add_mod_to_server(
    record: &mut ServerRecord,
    project: &str,
    version_id: Option<&str>,
    global_cfg: &GlobalConfig,
    on_progress: Option<ProgressCallback<'_>>,
) -> CoreResult<ModInstallResult> {
    let client = build_http_client(global_cfg)?;
    let resolved = modrinth::resolve_compatible_version(
        &client,
        project,
        record.config.core.kind,
        &record.config.core.mc_version,
        version_id,
        global_cfg,
    )
    .await?;

    let target_dir_name = record.config.core.kind.mod_dir_name();
    let target_dir = record.workdir().join(target_dir_name);
    fs::create_dir_all(&target_dir)?;

    let dest_path = target_dir.join(&resolved.filename);
    let sha256 = download_file_verified(
        &client,
        &resolved.download_url,
        &dest_path,
        None,
        3,
        on_progress,
    )
    .await?;

    // Remove previous jar if this project was already tracked under a different filename.
    if let Some(existing) = record
        .config
        .mods
        .iter()
        .find(|m| m.project.eq_ignore_ascii_case(project))
        && !existing.filename.is_empty()
        && existing.filename != resolved.filename
    {
        let old_path = target_dir.join(&existing.filename);
        let _ = fs::remove_file(old_path);
    }

    let entry = ModEntry {
        source: "modrinth".to_string(),
        project: project.to_string(),
        version_id: resolved.version_id.clone(),
        filename: resolved.filename.clone(),
        sha256: sha256.clone(),
    };

    if let Some(slot) = record
        .config
        .mods
        .iter_mut()
        .find(|m| m.project.eq_ignore_ascii_case(project))
    {
        *slot = entry;
    } else {
        record.config.mods.push(entry);
    }
    record.config.save_to_dir(&record.dir)?;

    Ok(ModInstallResult {
        project: project.to_string(),
        version_id: resolved.version_id,
        version_number: resolved.version_number,
        filename: resolved.filename,
        sha256,
        target_dir: target_dir.display().to_string(),
    })
}

pub fn remove_mod_from_server(record: &mut ServerRecord, project: &str) -> CoreResult<ModEntry> {
    let idx = record
        .config
        .mods
        .iter()
        .position(|m| {
            m.project.eq_ignore_ascii_case(project) || m.filename.eq_ignore_ascii_case(project)
        })
        .ok_or_else(|| {
            CoreError::Config(format!(
                "服务器 '{}' 的配置中未找到 Mod/插件 '{project}'",
                record.name
            ))
        })?;

    let removed = record.config.mods.remove(idx);
    if !removed.filename.is_empty() {
        let target = record
            .workdir()
            .join(record.config.core.kind.mod_dir_name())
            .join(&removed.filename);
        if target.exists() {
            fs::remove_file(&target)?;
        }
    }
    record.config.save_to_dir(&record.dir)?;
    Ok(removed)
}

pub async fn update_all_mods(
    record: &mut ServerRecord,
    global_cfg: &GlobalConfig,
) -> CoreResult<Vec<ModInstallResult>> {
    let projects: Vec<(String, String)> = record
        .config
        .mods
        .iter()
        .filter(|m| m.source == "modrinth")
        .map(|m| (m.project.clone(), m.version_id.clone()))
        .collect();

    let mut updated = Vec::new();
    let client = build_http_client(global_cfg)?;

    for (project, current_vid) in projects {
        let resolved = modrinth::resolve_compatible_version(
            &client,
            &project,
            record.config.core.kind,
            &record.config.core.mc_version,
            None,
            global_cfg,
        )
        .await?;

        if resolved.version_id == current_vid && !current_vid.is_empty() {
            continue;
        }
        let res = add_mod_to_server(
            record,
            &project,
            Some(&resolved.version_id),
            global_cfg,
            None,
        )
        .await?;
        updated.push(res);
    }

    Ok(updated)
}
