use reqwest::Client;
use serde::Deserialize;

use crate::config::{CoreKind, GlobalConfig};
use crate::cores::CoreDownloadSpec;
use crate::{CoreError, CoreResult};

const DEFAULT_PURPUR_API: &str = "https://api.purpurmc.org/v2";

#[derive(Debug, Deserialize)]
struct PurpurProject {
    versions: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct PurpurVersionDetail {
    builds: PurpurBuilds,
}

#[derive(Debug, Deserialize)]
struct PurpurBuilds {
    latest: String,
    all: Vec<String>,
}

pub async fn resolve_purpur(
    client: &Client,
    mc_version: &str,
    build: &str,
    global_cfg: &GlobalConfig,
) -> CoreResult<CoreDownloadSpec> {
    let base = if global_cfg.network.purpur_api.trim().is_empty() {
        DEFAULT_PURPUR_API
    } else {
        global_cfg.network.purpur_api.trim_end_matches('/')
    };

    let resolved_mc = if mc_version.eq_ignore_ascii_case("latest") || mc_version.is_empty() {
        let proj: PurpurProject = client
            .get(format!("{base}/purpur"))
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("请求 Purpur API 失败: {e}")))?
            .error_for_status()
            .map_err(|e| CoreError::Network(format!("Purpur API 错误: {e}")))?
            .json()
            .await
            .map_err(|e| CoreError::Network(format!("解析 Purpur 项目响应失败: {e}")))?;
        proj.versions
            .into_iter()
            .last()
            .ok_or_else(|| CoreError::Network("Purpur 未返回任何版本".to_string()))?
    } else {
        mc_version.to_string()
    };

    let ver_detail: PurpurVersionDetail = client
        .get(format!("{base}/purpur/{resolved_mc}"))
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("请求 Purpur {resolved_mc} 构建列表失败: {e}")))?
        .error_for_status()
        .map_err(|e| CoreError::Network(format!("Purpur 不支持版本 {resolved_mc}: {e}")))?
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("解析 Purpur 构建列表失败: {e}")))?;

    let resolved_build = if build.eq_ignore_ascii_case("latest") || build.is_empty() {
        ver_detail.builds.latest
    } else if ver_detail.builds.all.iter().any(|b| b == build) {
        build.to_string()
    } else {
        return Err(CoreError::Config(format!(
            "Purpur {resolved_mc} 不存在构建号 '{build}'"
        )));
    };

    let download_url = format!("{base}/purpur/{resolved_mc}/{resolved_build}/download");
    let filename = format!("purpur-{resolved_mc}-{resolved_build}.jar");

    Ok(CoreDownloadSpec {
        kind: CoreKind::Purpur,
        mc_version: resolved_mc,
        build: resolved_build,
        download_url,
        sha256: None,
        sha1: None,
        filename,
        source: "official".to_string(),
    })
}
