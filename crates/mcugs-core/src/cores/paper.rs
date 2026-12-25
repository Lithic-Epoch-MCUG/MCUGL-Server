use reqwest::Client;
use serde::Deserialize;

use crate::config::{CoreKind, GlobalConfig};
use crate::cores::CoreDownloadSpec;
use crate::{CoreError, CoreResult};

const DEFAULT_PAPER_API: &str = "https://api.papermc.io/v2";

#[derive(Debug, Deserialize)]
struct PaperProject {
    versions: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct PaperVersionBuilds {
    builds: Vec<u64>,
}

#[derive(Debug, Deserialize)]
struct PaperBuildDetail {
    build: u64,
    downloads: PaperDownloads,
}

#[derive(Debug, Deserialize)]
struct PaperDownloads {
    application: PaperApplication,
}

#[derive(Debug, Deserialize)]
struct PaperApplication {
    name: String,
    sha256: String,
}

pub async fn resolve_paper(
    client: &Client,
    mc_version: &str,
    build: &str,
    global_cfg: &GlobalConfig,
) -> CoreResult<CoreDownloadSpec> {
    let base = if global_cfg.network.paper_api.trim().is_empty() {
        DEFAULT_PAPER_API
    } else {
        global_cfg.network.paper_api.trim_end_matches('/')
    };

    let resolved_mc = if mc_version.eq_ignore_ascii_case("latest") || mc_version.is_empty() {
        let proj: PaperProject = client
            .get(format!("{base}/projects/paper"))
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("请求 PaperMC API 失败: {e}")))?
            .error_for_status()
            .map_err(|e| CoreError::Network(format!("PaperMC API 错误: {e}")))?
            .json()
            .await
            .map_err(|e| CoreError::Network(format!("解析 PaperMC 项目响应失败: {e}")))?;
        proj.versions
            .into_iter()
            .last()
            .ok_or_else(|| CoreError::Network("PaperMC 未返回任何版本".to_string()))?
    } else {
        mc_version.to_string()
    };

    let build_num: u64 = if build.eq_ignore_ascii_case("latest") || build.is_empty() {
        let builds: PaperVersionBuilds = client
            .get(format!("{base}/projects/paper/versions/{resolved_mc}"))
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("请求 PaperMC 构建列表失败: {e}")))?
            .error_for_status()
            .map_err(|e| {
                CoreError::Network(format!("未找到 Paper {resolved_mc} 版本构建列表: {e}"))
            })?
            .json()
            .await
            .map_err(|e| CoreError::Network(format!("解析 PaperMC 构建列表失败: {e}")))?;
        *builds
            .builds
            .last()
            .ok_or_else(|| CoreError::Network(format!("Paper {resolved_mc} 无可用构建")))?
    } else {
        build
            .parse::<u64>()
            .map_err(|_| CoreError::Config(format!("无效的 Paper 构建号: '{build}'")))?
    };

    let detail: PaperBuildDetail = client
        .get(format!(
            "{base}/projects/paper/versions/{resolved_mc}/builds/{build_num}"
        ))
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("请求 PaperMC 构建详情失败: {e}")))?
        .error_for_status()
        .map_err(|e| CoreError::Network(format!("PaperMC 构建 #{build_num} 不存在: {e}")))?
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("解析 PaperMC 构建详情失败: {e}")))?;

    let filename = detail.downloads.application.name;
    let download_url = format!(
        "{base}/projects/paper/versions/{resolved_mc}/builds/{}/downloads/{filename}",
        detail.build
    );

    Ok(CoreDownloadSpec {
        kind: CoreKind::Paper,
        mc_version: resolved_mc,
        build: detail.build.to_string(),
        download_url,
        sha256: Some(detail.downloads.application.sha256),
        sha1: None,
        filename,
        source: "official".to_string(),
    })
}
