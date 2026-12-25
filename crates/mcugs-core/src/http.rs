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

/// Optional expected checksum for downloaded files.
#[derive(Debug, Clone, Copy)]
pub enum ExpectedChecksum<'a> {
    None,
    Sha256(&'a str),
    Sha1(&'a str),
}

/// Build a rustls-backed HTTP client respecting global config proxy and environment variables.
pub fn build_http_client(global_cfg: &GlobalConfig) -> CoreResult<Client> {
    let mut builder = Client::builder()
        .user_agent(format!(
            "mcugs/{} (+https://github.com/Lithic-Epoch-MCUG/MCUGL-Server)",
            env!("CARGO_PKG_VERSION")
        ))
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
    on_progress: Option<ProgressCallback<'_>>,
) -> CoreResult<String> {
    let expected = match expected_sha256 {
        Some(h) if !h.trim().is_empty() => ExpectedChecksum::Sha256(h),
        _ => ExpectedChecksum::None,
    };
    download_file_with_checksum(client, url, dest, expected, max_retries, on_progress).await
}

/// Download a file verifying either SHA256 or SHA1, always returning the file's SHA256 hex digest.
pub async fn download_file_with_checksum(
    client: &Client,
    url: &str,
    dest: &Path,
    expected: ExpectedChecksum<'_>,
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
        match download_once(client, url, &part_path, expected, &mut on_progress).await {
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
    expected: ExpectedChecksum<'_>,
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
    let mut sha256_hasher = Sha256::new();
    let mut sha1_hasher = matches!(expected, ExpectedChecksum::Sha1(_)).then(Sha1::new);
    let mut downloaded: u64 = 0;

    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| CoreError::Network(format!("读取响应流失败: {e}")))?;
        file.write_all(&bytes).await?;
        sha256_hasher.update(&bytes);
        if let Some(ref mut s1) = sha1_hasher {
            s1.update(&bytes);
        }
        downloaded += bytes.len() as u64;
        if let Some(cb) = on_progress.as_deref_mut() {
            cb(downloaded, total);
        }
    }

    file.flush().await?;
    drop(file);

    let actual_sha256 = hex::encode(sha256_hasher.finalize());

    match expected {
        ExpectedChecksum::None => {}
        ExpectedChecksum::Sha256(exp) => {
            let exp_clean = exp.trim().to_ascii_lowercase();
            if !exp_clean.is_empty() && actual_sha256 != exp_clean {
                return Err(CoreError::ChecksumMismatch {
                    file: part_path.display().to_string(),
                    expected: format!("sha256:{exp_clean}"),
                    actual: format!("sha256:{actual_sha256}"),
                });
            }
        }
        ExpectedChecksum::Sha1(exp) => {
            let exp_clean = exp.trim().to_ascii_lowercase();
            if !exp_clean.is_empty()
                && let Some(s1) = sha1_hasher
            {
                let actual_sha1 = hex::encode(s1.finalize());
                if actual_sha1 != exp_clean {
                    return Err(CoreError::ChecksumMismatch {
                        file: part_path.display().to_string(),
                        expected: format!("sha1:{exp_clean}"),
                        actual: format!("sha1:{actual_sha1}"),
                    });
                }
            }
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

/// Minimal FIPS 180-4 SHA-1 implementation for verifying mirror checksums (e.g. FastMirror).
struct Sha1 {
    state: [u32; 5],
    len_bits: u64,
    buf: [u8; 64],
    buf_len: usize,
}

impl Sha1 {
    fn new() -> Self {
        Self {
            state: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0],
            len_bits: 0,
            buf: [0; 64],
            buf_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.len_bits = self.len_bits.wrapping_add((data.len() as u64) * 8);

        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }

        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }

        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 20] {
        let total_bits = self.len_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;

        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = [0u8; 20];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sha1_vectors() {
        let mut h = Sha1::new();
        h.update(b"");
        assert_eq!(
            hex::encode(h.finalize()),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );

        let mut h2 = Sha1::new();
        h2.update(b"abc");
        assert_eq!(
            hex::encode(h2.finalize()),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );

        let mut h3 = Sha1::new();
        h3.update(b"The quick brown fox ");
        h3.update(b"jumps over the lazy dog");
        assert_eq!(
            hex::encode(h3.finalize()),
            "2fd4e1c67a2d28fced849ee1bb76e7391b93eb12"
        );
    }
}
