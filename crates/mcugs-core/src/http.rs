use std::fs;
use std::path::Path;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Client;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::config::GlobalConfig;
use crate::{CoreError, CoreResult};

pub type ProgressCallback<'a> = &'a mut (dyn FnMut(u64, Option<u64>) + Send);

/// Build a rustls-backed HTTP client respecting global config proxy and environment variables.
pub fn build_http_client(global_cfg: &GlobalConfig) -> CoreResult<Client> {
    let mut builder = Client::builder()
        .user_agent(format!("mcugs/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(600));

    if !global_cfg.network.proxy.trim().is_empty() {
        let proxy = reqwest::Proxy::all(global_cfg.network.proxy.trim())
            .map_err(|e| CoreError::Config(format!("无效的代理地址: {e}")))?;
        builder = builder.proxy(proxy);
    }

    builder
        .build()
        .map_err(|e| CoreError::Network(format!("初始化 HTTP 客户端失败: {e}")))
}

/// Download a file to `dest` via a temporary `.part` file, verifying optional SHA256
/// and atomically renaming into place. Cleans up partial files on any failure.
pub async fn download_file_verified(
    client: &Client,
    url: &str,
    dest: &Path,
    expected_sha256: Option<&str>,
    max_retries: usize,
    mut on_progress: Option<ProgressCallback<'_>>,
) -> CoreResult<String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }

    let part_path = dest.with_extension(format!(
        "{}.part",
        dest.extension().and_then(|e| e.to_str()).unwrap_or("dl")
    ));

    let attempts = max_retries.max(1);
    let mut last_err = None;

    for attempt in 1..=attempts {
        match download_once(client, url, &part_path, expected_sha256, &mut on_progress).await {
            Ok(actual_sha256) => {
                fs::rename(&part_path, dest)?;
                return Ok(actual_sha256);
            }
            Err(err) => {
                let _ = fs::remove_file(&part_path);
                let is_checksum = matches!(err, CoreError::ChecksumMismatch { .. });
                last_err = Some(err);
                if is_checksum || attempt == attempts {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
            }
        }
    }

    Err(last_err.unwrap_or_else(|| CoreError::Network(format!("下载失败: {url}"))))
}

async fn download_once(
    client: &Client,
    url: &str,
    part_path: &Path,
    expected_sha256: Option<&str>,
    on_progress: &mut Option<ProgressCallback<'_>>,
) -> CoreResult<String> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("请求 {url} 失败: {e}")))?;

    if !resp.status().is_success() {
        return Err(CoreError::Network(format!(
            "下载 {url} 返回 HTTP {}",
            resp.status()
        )));
    }

    let total = resp.content_length();
    let mut file = tokio::fs::File::create(part_path).await?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;

    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| CoreError::Network(format!("读取响应流失败: {e}")))?;
        file.write_all(&bytes).await?;
        hasher.update(&bytes);
        downloaded += bytes.len() as u64;
        if let Some(cb) = on_progress.as_deref_mut() {
            cb(downloaded, total);
        }
    }

    file.flush().await?;
    drop(file);

    let actual_sha256 = hex::encode(hasher.finalize());
    if let Some(expected) = expected_sha256 {
        let expected_clean = expected.trim().to_ascii_lowercase();
        if !expected_clean.is_empty() && actual_sha256 != expected_clean {
            return Err(CoreError::ChecksumMismatch {
                file: part_path.display().to_string(),
                expected: expected_clean,
                actual: actual_sha256,
            });
        }
    }

    Ok(actual_sha256)
}

/// Compute SHA256 hex digest of a local file.
pub fn compute_file_sha256(path: &Path) -> CoreResult<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(hex::encode(hasher.finalize()))
}
