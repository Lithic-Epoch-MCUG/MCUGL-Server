use reqwest::Client;
use serde::Deserialize;

use crate::config::{CoreKind, GlobalConfig};
use crate::mods::{ModSearchHit, modrinth_loaders_for_core};
use crate::{CoreError, CoreResult};

const DEFAULT_MODRINTH_API: &str = "https://api.modrinth.com/v2";

#[derive(Debug, Deserialize)]
struct SearchResponse {
    hits: Vec<RawSearchHit>,
}

#[derive(Debug, Deserialize)]
struct RawSearchHit {
    project_id: String,
    slug: String,
    title: String,
    description: String,
    downloads: u64,
    project_type: String,
}

#[derive(Debug, Deserialize)]
struct ModrinthVersion {
    id: String,
    version_number: String,
    files: Vec<ModrinthFile>,
}

#[derive(Debug, Deserialize)]
struct ModrinthFile {
    url: String,
    filename: String,
    primary: bool,
}

#[derive(Debug, Clone)]
pub struct ResolvedModVersion {
    pub version_id: String,
    pub version_number: String,
    pub filename: String,
    pub download_url: String,
}

fn api_base(global_cfg: &GlobalConfig) -> &str {
    if global_cfg.network.modrinth_api.trim().is_empty() {
        DEFAULT_MODRINTH_API
    } else {
        global_cfg.network.modrinth_api.trim_end_matches('/')
    }
}

pub async fn search(
    client: &Client,
    query: &str,
    core_kind: Option<CoreKind>,
    mc_version: Option<&str>,
    limit: usize,
    global_cfg: &GlobalConfig,
) -> CoreResult<Vec<ModSearchHit>> {
    let base = api_base(global_cfg);
    let mut facets: Vec<Vec<String>> = Vec::new();

    if let Some(kind) = core_kind {
        let loaders = modrinth_loaders_for_core(kind);
        if !loaders.is_empty() {
            facets.push(
                loaders
                    .into_iter()
                    .map(|l| format!("categories:{l}"))
                    .collect(),
            );
        }
    }
    if let Some(mc) = mc_version
        && !mc.trim().is_empty()
    {
        facets.push(vec![format!("versions:{mc}")]);
    }

    let mut req = client
        .get(format!("{base}/search"))
        .query(&[("query", query), ("limit", &limit.clamp(1, 50).to_string())]);

    if !facets.is_empty() {
        let facets_json = serde_json::to_string(&facets).unwrap_or_default();
        req = req.query(&[("facets", facets_json)]);
    }

    let resp: SearchResponse = req
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("搜索 Modrinth 失败: {e}")))?
        .error_for_status()
        .map_err(|e| CoreError::Network(format!("Modrinth API 返回错误: {e}")))?
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("解析 Modrinth 搜索响应失败: {e}")))?;

    Ok(resp
        .hits
        .into_iter()
        .map(|h| ModSearchHit {
            project_id: h.project_id,
            slug: h.slug,
            title: h.title,
            description: h.description,
            downloads: h.downloads,
            project_type: h.project_type,
        })
        .collect())
}

pub async fn resolve_compatible_version(
    client: &Client,
    project: &str,
    core_kind: CoreKind,
    mc_version: &str,
    pinned_version_id: Option<&str>,
    global_cfg: &GlobalConfig,
) -> CoreResult<ResolvedModVersion> {
    let base = api_base(global_cfg);

    if let Some(vid) = pinned_version_id
        && !vid.trim().is_empty()
    {
        let ver: ModrinthVersion = client
            .get(format!("{base}/version/{vid}"))
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("请求 Modrinth 版本 {vid} 失败: {e}")))?
            .error_for_status()
            .map_err(|e| CoreError::Network(format!("Modrinth 版本 {vid} 不存在: {e}")))?
            .json()
            .await
            .map_err(|e| CoreError::Network(format!("解析 Modrinth 版本失败: {e}")))?;
        return extract_primary_file(project, ver);
    }

    let loaders = modrinth_loaders_for_core(core_kind);
    let mut req = client.get(format!("{base}/project/{project}/version"));
    if !loaders.is_empty() {
        let loaders_json = serde_json::to_string(&loaders).unwrap_or_default();
        req = req.query(&[("loaders", loaders_json)]);
    }
    if !mc_version.trim().is_empty() {
        let versions_json = serde_json::to_string(&[mc_version]).unwrap_or_default();
        req = req.query(&[("game_versions", versions_json)]);
    }

    let versions: Vec<ModrinthVersion> = req
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("查询 Modrinth 项目 '{project}' 版本失败: {e}")))?
        .error_for_status()
        .map_err(|e| CoreError::Network(format!("Modrinth 项目 '{project}' 查询错误: {e}")))?
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("解析 Modrinth 版本列表失败: {e}")))?;

    let chosen = versions.into_iter().next().ok_or_else(|| {
        CoreError::Config(format!(
            "在 Modrinth 上未找到适用于 {core_kind} / MC {mc_version} 的 '{project}' 兼容版本"
        ))
    })?;

    extract_primary_file(project, chosen)
}

fn extract_primary_file(project: &str, ver: ModrinthVersion) -> CoreResult<ResolvedModVersion> {
    let file = ver
        .files
        .iter()
        .find(|f| f.primary)
        .or_else(|| ver.files.first())
        .ok_or_else(|| {
            CoreError::Network(format!(
                "Modrinth 项目 '{project}' 版本 {} 未包含可下载文件",
                ver.id
            ))
        })?;

    Ok(ResolvedModVersion {
        version_id: ver.id,
        version_number: ver.version_number,
        filename: file.filename.clone(),
        download_url: file.url.clone(),
    })
}
