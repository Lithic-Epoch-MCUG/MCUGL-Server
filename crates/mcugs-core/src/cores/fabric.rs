use reqwest::Client;
use serde::Deserialize;

use crate::config::{CoreKind, GlobalConfig};
use crate::cores::CoreDownloadSpec;
use crate::{CoreError, CoreResult};

const DEFAULT_FABRIC_META_API: &str = "https://meta.fabricmc.net/v2";

#[derive(Debug, Deserialize)]
struct FabricGameVersion {
    version: String,
    stable: bool,
}

#[derive(Debug, Deserialize)]
struct FabricLoaderEntry {
    loader: FabricLoaderVersion,
}

#[derive(Debug, Deserialize)]
struct FabricLoaderVersion {
    version: String,
    stable: bool,
}

#[derive(Debug, Deserialize)]
struct FabricInstallerVersion {
    version: String,
    stable: bool,
}

pub async fn resolve_fabric(
    client: &Client,
    mc_version: &str,
    build: &str,
    global_cfg: &GlobalConfig,
) -> CoreResult<CoreDownloadSpec> {
    let base = if global_cfg.network.fabric_meta_api.trim().is_empty() {
        DEFAULT_FABRIC_META_API
    } else {
        global_cfg.network.fabric_meta_api.trim_end_matches('/')
    };

    let resolved_mc = if mc_version.eq_ignore_ascii_case("latest") || mc_version.is_empty() {
        let games: Vec<FabricGameVersion> = client
            .get(format!("{base}/versions/game"))
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("请求 Fabric Meta 游戏版本失败: {e}")))?
            .error_for_status()
            .map_err(|e| CoreError::Network(format!("Fabric Meta API 错误: {e}")))?
            .json()
            .await
            .map_err(|e| CoreError::Network(format!("解析 Fabric 游戏版本失败: {e}")))?;
        games
            .iter()
            .find(|g| g.stable)
            .or_else(|| games.first())
            .map(|g| g.version.clone())
            .ok_or_else(|| CoreError::Network("Fabric Meta 未返回任何游戏版本".to_string()))?
    } else {
        mc_version.to_string()
    };

    let loaders: Vec<FabricLoaderEntry> = client
        .get(format!("{base}/versions/loader/{resolved_mc}"))
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("请求 Fabric Loader 版本失败: {e}")))?
        .error_for_status()
        .map_err(|e| CoreError::Network(format!("Fabric 不支持 MC 版本 {resolved_mc}: {e}")))?
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("解析 Fabric Loader 列表失败: {e}")))?;

    let loader_ver = if build.eq_ignore_ascii_case("latest") || build.is_empty() {
        loaders
            .iter()
            .find(|l| l.loader.stable)
            .or_else(|| loaders.first())
            .map(|l| l.loader.version.clone())
            .ok_or_else(|| {
                CoreError::Network(format!("未找到适用于 {resolved_mc} 的 Fabric Loader"))
            })?
    } else {
        build.to_string()
    };

    let installers: Vec<FabricInstallerVersion> = client
        .get(format!("{base}/versions/installer"))
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("请求 Fabric Installer 版本失败: {e}")))?
        .error_for_status()
        .map_err(|e| CoreError::Network(format!("Fabric Installer API 错误: {e}")))?
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("解析 Fabric Installer 列表失败: {e}")))?;

    let installer_ver = installers
        .iter()
        .find(|i| i.stable)
        .or_else(|| installers.first())
        .map(|i| i.version.clone())
        .ok_or_else(|| CoreError::Network("未找到 Fabric Installer 版本".to_string()))?;

    let download_url =
        format!("{base}/versions/loader/{resolved_mc}/{loader_ver}/{installer_ver}/server/jar");
    let filename =
        format!("fabric-server-mc.{resolved_mc}-loader.{loader_ver}-launcher.{installer_ver}.jar");

    Ok(CoreDownloadSpec {
        kind: CoreKind::Fabric,
        mc_version: resolved_mc,
        build: loader_ver,
        download_url,
        sha256: None,
        sha1: None,
        filename,
        source: "official".to_string(),
    })
}
