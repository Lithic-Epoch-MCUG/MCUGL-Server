use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::config::{CoreKind, GlobalConfig};
use crate::cores::CoreDownloadSpec;
use crate::{CoreError, CoreResult};

pub const DEFAULT_FASTMIRROR_API: &str = "https://download.fastmirror.net/api/v3";

#[derive(Debug, Deserialize)]
struct FastMirrorEnvelope<T> {
    data: Option<T>,
    success: bool,
    #[serde(default)]
    message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FastMirrorCoreSummary {
    pub name: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub homepage: String,
    #[serde(default)]
    pub recommend: bool,
    #[serde(default)]
    pub mc_versions: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct FastMirrorBuildsPage {
    builds: Vec<FastMirrorBuildSummary>,
}

#[derive(Debug, Deserialize)]
struct FastMirrorBuildSummary {
    core_version: String,
    #[serde(default)]
    sha1: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FastMirrorBuildDetail {
    mc_version: String,
    core_version: String,
    #[serde(default)]
    sha1: Option<String>,
    filename: String,
    download_url: String,
}

fn api_base(global_cfg: &GlobalConfig) -> &str {
    if global_cfg.network.fastmirror_api.trim().is_empty() {
        DEFAULT_FASTMIRROR_API
    } else {
        global_cfg.network.fastmirror_api.trim_end_matches('/')
    }
}

/// Map `CoreKind` to FastMirror's canonical core name.
pub fn fastmirror_core_name(kind: CoreKind) -> Option<&'static str> {
    match kind {
        CoreKind::Paper => Some("Paper"),
        CoreKind::Purpur => Some("Purpur"),
        CoreKind::Leaves => Some("Leaves"),
        CoreKind::Folia => Some("Folia"),
        CoreKind::Fabric => Some("Fabric"),
        CoreKind::Forge => Some("Forge"),
        CoreKind::Arclight => Some("Arclight"),
        CoreKind::Vanilla => Some("Vanilla"),
        CoreKind::Neoforge | CoreKind::Custom => None,
    }
}

/// Fetch all server cores listed on FastMirror v3.
pub async fn list_fastmirror_cores(
    client: &Client,
    global_cfg: &GlobalConfig,
) -> CoreResult<Vec<FastMirrorCoreSummary>> {
    let base = api_base(global_cfg);
    let env: FastMirrorEnvelope<Vec<FastMirrorCoreSummary>> = client
        .get(base)
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("请求 FastMirror API 失败: {e}")))?
        .error_for_status()
        .map_err(|e| CoreError::Network(format!("FastMirror API 返回错误: {e}")))?
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("解析 FastMirror 核心列表失败: {e}")))?;

    if !env.success {
        return Err(CoreError::Network(format!(
            "FastMirror API 失败: {}",
            env.message
        )));
    }
    Ok(env.data.unwrap_or_default())
}

/// Resolve a server core download from FastMirror (`https://www.fastmirror.net/`).
pub async fn resolve_fastmirror(
    client: &Client,
    kind: CoreKind,
    mc_version: &str,
    build: &str,
    global_cfg: &GlobalConfig,
) -> CoreResult<CoreDownloadSpec> {
    let fm_name = fastmirror_core_name(kind)
        .ok_or_else(|| CoreError::Config(format!("FastMirror 暂不支持核心类型 '{kind}'")))?;
    let base = api_base(global_cfg);

    let resolved_mc = if mc_version.eq_ignore_ascii_case("latest") || mc_version.is_empty() {
        let env: FastMirrorEnvelope<FastMirrorCoreSummary> = client
            .get(format!("{base}/{fm_name}"))
            .send()
            .await
            .map_err(|e| {
                CoreError::Network(format!("请求 FastMirror {fm_name} 版本列表失败: {e}"))
            })?
            .error_for_status()
            .map_err(|e| CoreError::Network(format!("FastMirror 查询 {fm_name} 失败: {e}")))?
            .json()
            .await
            .map_err(|e| CoreError::Network(format!("解析 FastMirror 版本列表失败: {e}")))?;

        let summary = env
            .data
            .ok_or_else(|| CoreError::Network(format!("FastMirror 未返回 {fm_name} 的版本信息")))?;
        pick_latest_mc_version(&summary.mc_versions).ok_or_else(|| {
            CoreError::Network(format!("FastMirror {fm_name} 没有任何可用 MC 版本"))
        })?
    } else {
        mc_version.to_string()
    };

    // Fetch builds list for (fm_name, resolved_mc).
    let builds_url = format!("{base}/{fm_name}/{resolved_mc}?limit=50");
    let builds_env: FastMirrorEnvelope<FastMirrorBuildsPage> = client
        .get(&builds_url)
        .send()
        .await
        .map_err(|e| {
            CoreError::Network(format!(
                "请求 FastMirror {fm_name} {resolved_mc} 构建列表失败: {e}"
            ))
        })?
        .error_for_status()
        .map_err(|e| {
            CoreError::Network(format!(
                "FastMirror 未找到 {fm_name} {resolved_mc} 构建: {e}"
            ))
        })?
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("解析 FastMirror 构建列表失败: {e}")))?;

    if !builds_env.success {
        return Err(CoreError::Network(format!(
            "FastMirror 查询 {fm_name} {resolved_mc} 失败: {}",
            builds_env.message
        )));
    }

    let builds = builds_env.data.map(|p| p.builds).unwrap_or_default();
    if builds.is_empty() {
        return Err(CoreError::Network(format!(
            "FastMirror 上 {fm_name} {resolved_mc} 无可用构建"
        )));
    }

    let chosen_core_version = if build.eq_ignore_ascii_case("latest") || build.is_empty() {
        builds[0].core_version.clone()
    } else {
        // Match exact core_version (e.g. "build232") or numeric shorthand (e.g. "232" -> "build232")
        let prefixed = format!("build{build}");
        builds
            .iter()
            .find(|b| {
                b.core_version.eq_ignore_ascii_case(build)
                    || b.core_version.eq_ignore_ascii_case(&prefixed)
            })
            .map(|b| b.core_version.clone())
            .unwrap_or_else(|| build.to_string())
    };

    // Fetch build detail to get canonical download_url, filename, and sha1.
    let detail_url = format!("{base}/{fm_name}/{resolved_mc}/{chosen_core_version}");
    let detail_env: FastMirrorEnvelope<FastMirrorBuildDetail> = client
        .get(&detail_url)
        .send()
        .await
        .map_err(|e| {
            CoreError::Network(format!(
                "请求 FastMirror 构建详情 {fm_name} {resolved_mc} {chosen_core_version} 失败: {e}"
            ))
        })?
        .error_for_status()
        .map_err(|e| {
            CoreError::Network(format!(
                "FastMirror 构建 {fm_name} {resolved_mc} {chosen_core_version} 不存在: {e}"
            ))
        })?
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("解析 FastMirror 构建详情失败: {e}")))?;

    let detail = detail_env.data.ok_or_else(|| {
        CoreError::Network(format!(
            "FastMirror 未返回构建详情 ({})",
            detail_env.message
        ))
    })?;

    let fallback_sha1 = builds
        .iter()
        .find(|b| b.core_version == detail.core_version)
        .and_then(|b| b.sha1.clone());

    Ok(CoreDownloadSpec {
        kind,
        mc_version: detail.mc_version,
        build: detail.core_version,
        download_url: detail.download_url,
        sha256: None,
        sha1: detail.sha1.or(fallback_sha1),
        filename: detail.filename,
        source: "fastmirror".to_string(),
    })
}

/// Pick the highest stable numeric release from FastMirror's `mc_versions` list.
pub fn pick_latest_mc_version(versions: &[String]) -> Option<String> {
    let mut stable: Vec<(&String, Vec<u32>)> = versions
        .iter()
        .filter(|v| {
            let lower = v.to_ascii_lowercase();
            !lower.contains("rc")
                && !lower.contains("pre")
                && !lower.contains("snapshot")
                && !lower.contains('w')
                && v.split('.')
                    .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        })
        .map(|v| {
            let nums = v
                .split('.')
                .filter_map(|p| p.parse::<u32>().ok())
                .collect::<Vec<_>>();
            (v, nums)
        })
        .collect();

    stable.sort_by(|a, b| a.1.cmp(&b.1));
    stable
        .pop()
        .map(|(v, _)| v.clone())
        .or_else(|| versions.first().cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pick_latest_mc_version() {
        let versions = vec![
            "26.4-rc-2".into(),
            "1.9.4".into(),
            "1.21.4".into(),
            "1.21.11-rc1".into(),
            "1.21.11".into(),
            "1.20.6".into(),
        ];
        assert_eq!(
            pick_latest_mc_version(&versions),
            Some("1.21.11".to_string())
        );
    }
}
