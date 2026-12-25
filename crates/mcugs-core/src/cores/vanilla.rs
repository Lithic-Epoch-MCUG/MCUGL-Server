use reqwest::Client;
use serde::Deserialize;

use crate::config::CoreKind;
use crate::cores::CoreDownloadSpec;
use crate::{CoreError, CoreResult};

const MOJANG_MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

#[derive(Debug, Deserialize)]
struct VersionManifest {
    latest: LatestVersions,
    versions: Vec<VersionEntry>,
}

#[derive(Debug, Deserialize)]
struct LatestVersions {
    release: String,
}

#[derive(Debug, Deserialize)]
struct VersionEntry {
    id: String,
    url: String,
}

#[derive(Debug, Deserialize)]
struct VersionMeta {
    downloads: VersionDownloads,
}

#[derive(Debug, Deserialize)]
struct VersionDownloads {
    server: Option<DownloadAsset>,
}

#[derive(Debug, Deserialize)]
struct DownloadAsset {
    url: String,
}

pub async fn resolve_vanilla(client: &Client, mc_version: &str) -> CoreResult<CoreDownloadSpec> {
    let manifest: VersionManifest = client
        .get(MOJANG_MANIFEST_URL)
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("请求 Mojang 版本清单失败: {e}")))?
        .error_for_status()
        .map_err(|e| CoreError::Network(format!("Mojang 版本清单错误: {e}")))?
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("解析 Mojang 版本清单失败: {e}")))?;

    let resolved_mc = if mc_version.eq_ignore_ascii_case("latest") || mc_version.is_empty() {
        manifest.latest.release
    } else {
        mc_version.to_string()
    };

    let entry = manifest
        .versions
        .into_iter()
        .find(|v| v.id == resolved_mc)
        .ok_or_else(|| CoreError::Config(format!("未找到 Vanilla 版本 '{resolved_mc}'")))?;

    let meta: VersionMeta = client
        .get(&entry.url)
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("请求 Vanilla 版本元数据失败: {e}")))?
        .error_for_status()
        .map_err(|e| CoreError::Network(format!("Vanilla 版本元数据错误: {e}")))?
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("解析 Vanilla 版本元数据失败: {e}")))?;

    let server_asset = meta
        .downloads
        .server
        .ok_or_else(|| CoreError::Config(format!("Vanilla {resolved_mc} 不提供服务端 jar")))?;

    Ok(CoreDownloadSpec {
        kind: CoreKind::Vanilla,
        mc_version: resolved_mc.clone(),
        build: resolved_mc.clone(),
        download_url: server_asset.url,
        sha256: None,
        sha1: None,
        filename: format!("vanilla-{resolved_mc}.jar"),
        source: "official".to_string(),
    })
}
