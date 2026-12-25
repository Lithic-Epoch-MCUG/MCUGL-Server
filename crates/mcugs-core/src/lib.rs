pub mod backup;
pub mod config;
pub mod cores;
pub mod doctor;
pub mod http;
pub mod java;
pub mod jvm;
pub mod mods;
pub mod paths;
pub mod ping;
pub mod properties;
pub mod systemd;

use mcugs_protocol::exit_code;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("配置错误: {0}")]
    Config(String),

    #[error("服务器 '{0}' 不存在")]
    ServerNotFound(String),

    #[error("服务器状态错误: {0}")]
    InvalidState(String),

    #[error("网络请求失败: {0}")]
    Network(String),

    #[error("文件校验失败 ({file}): 期望 {expected}, 实际 {actual}")]
    ChecksumMismatch {
        file: String,
        expected: String,
        actual: String,
    },

    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),

    #[error("{0}")]
    Other(String),
}

impl CoreError {
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Config(_) => exit_code::USAGE_OR_CONFIG_ERROR,
            Self::ServerNotFound(_) | Self::InvalidState(_) => exit_code::SERVER_STATE_ERROR,
            Self::Network(_) | Self::ChecksumMismatch { .. } => {
                exit_code::NETWORK_OR_CHECKSUM_ERROR
            }
            Self::Io(_) | Self::Other(_) => exit_code::GENERAL_ERROR,
        }
    }
}

pub type CoreResult<T> = Result<T, CoreError>;
