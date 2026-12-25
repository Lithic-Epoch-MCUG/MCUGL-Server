use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::jvm::parse_memory_bytes;
use crate::paths::McugsPaths;
use crate::{CoreError, CoreResult};

pub const CONFIG_FILENAME: &str = "mcug.toml";
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// Global configuration stored at `$MCUGS_HOME/config.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GlobalConfig {
    #[serde(default)]
    pub network: NetworkConfig,
    #[serde(default)]
    pub backup: DefaultBackupConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NetworkConfig {
    #[serde(default)]
    pub proxy: String,
    #[serde(default)]
    pub core_source: String,
    #[serde(default)]
    pub java_source: String,
    #[serde(default)]
    pub fastmirror_api: String,
    #[serde(default)]
    pub adoptium_api: String,
    #[serde(default)]
    pub tuna_adoptium_mirror: String,
    #[serde(default)]
    pub azul_api: String,
    #[serde(default)]
    pub paper_api: String,
    #[serde(default)]
    pub purpur_api: String,
    #[serde(default)]
    pub fabric_meta_api: String,
    #[serde(default)]
    pub modrinth_api: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DefaultBackupConfig {
    #[serde(default = "default_keep_last")]
    pub keep_last: usize,
    #[serde(default = "default_compression")]
    pub compression: CompressionKind,
}

impl Default for DefaultBackupConfig {
    fn default() -> Self {
        Self {
            keep_last: default_keep_last(),
            compression: default_compression(),
        }
    }
}

impl GlobalConfig {
    pub fn load(paths: &McugsPaths) -> CoreResult<Self> {
        let path = paths.config_file();
        if !path.exists() {
            return Ok(Self::default());
        }
        let content = fs::read_to_string(&path)?;
        toml::from_str(&content)
            .map_err(|e| CoreError::Config(format!("解析 {} 失败: {e}", path.display())))
    }

    pub fn save(&self, paths: &McugsPaths) -> CoreResult<()> {
        paths.ensure_base_dirs()?;
        let content = toml::to_string_pretty(self)
            .map_err(|e| CoreError::Config(format!("序列化全局配置失败: {e}")))?;
        fs::write(paths.config_file(), content)?;
        Ok(())
    }
}

/// Declarative per-server configuration stored in `<server_dir>/mcug.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub server: ServerSection,
    pub core: CoreSection,
    #[serde(default)]
    pub java: JavaSection,
    #[serde(default)]
    pub jvm: JvmSection,
    #[serde(default)]
    pub lifecycle: LifecycleSection,
    #[serde(default)]
    pub restart: RestartSection,
    #[serde(default)]
    pub backup: BackupSection,
    #[serde(default)]
    pub mods: Vec<ModEntry>,
}

fn default_schema_version() -> u32 {
    CURRENT_SCHEMA_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerSection {
    pub name: String,
    #[serde(default = "default_workdir")]
    pub workdir: String,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default)]
    pub eula_accepted: bool,
}

fn default_workdir() -> String {
    ".".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CoreKind {
    Vanilla,
    Paper,
    Purpur,
    Leaves,
    Folia,
    Fabric,
    Forge,
    Arclight,
    Neoforge,
    Custom,
}

impl CoreKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Vanilla => "vanilla",
            Self::Paper => "paper",
            Self::Purpur => "purpur",
            Self::Leaves => "leaves",
            Self::Folia => "folia",
            Self::Fabric => "fabric",
            Self::Forge => "forge",
            Self::Arclight => "arclight",
            Self::Neoforge => "neoforge",
            Self::Custom => "custom",
        }
    }

    pub fn is_plugin_server(&self) -> bool {
        matches!(
            self,
            Self::Paper | Self::Purpur | Self::Leaves | Self::Folia
        )
    }

    pub fn mod_dir_name(&self) -> &'static str {
        if self.is_plugin_server() {
            "plugins"
        } else {
            "mods"
        }
    }
}

impl std::fmt::Display for CoreKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CoreKind {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "vanilla" => Ok(Self::Vanilla),
            "paper" => Ok(Self::Paper),
            "purpur" => Ok(Self::Purpur),
            "leaves" => Ok(Self::Leaves),
            "folia" => Ok(Self::Folia),
            "fabric" => Ok(Self::Fabric),
            "forge" => Ok(Self::Forge),
            "arclight" => Ok(Self::Arclight),
            "neoforge" => Ok(Self::Neoforge),
            "custom" => Ok(Self::Custom),
            other => Err(CoreError::Config(format!(
                "不支持的核心类型 '{other}'，可选值: vanilla, paper, purpur, leaves, folia, fabric, forge, arclight, neoforge, custom"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreSection {
    pub kind: CoreKind,
    #[serde(default = "default_mc_version")]
    pub mc_version: String,
    #[serde(default = "default_build")]
    pub build: String,
    #[serde(default = "default_jar")]
    pub jar: String,
    #[serde(default)]
    pub sha256: String,
}

fn default_mc_version() -> String {
    "1.21.4".to_string()
}

fn default_build() -> String {
    "latest".to_string()
}

fn default_jar() -> String {
    "server.jar".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JavaSection {
    #[serde(default = "default_java_version")]
    pub version: u32,
    #[serde(default)]
    pub binary: String,
}

fn default_java_version() -> u32 {
    21
}

impl Default for JavaSection {
    fn default() -> Self {
        Self {
            version: default_java_version(),
            binary: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JvmPreset {
    None,
    Aikar,
    ZgcGen,
}

impl std::fmt::Display for JvmPreset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::None => "none",
            Self::Aikar => "aikar",
            Self::ZgcGen => "zgc-gen",
        };
        f.write_str(s)
    }
}

impl FromStr for JvmPreset {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(Self::None),
            "aikar" => Ok(Self::Aikar),
            "zgc-gen" | "zgc" => Ok(Self::ZgcGen),
            other => Err(CoreError::Config(format!(
                "不支持的 JVM 预设 '{other}'，可选值: none, aikar, zgc-gen"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JvmSection {
    #[serde(default = "default_memory_min")]
    pub memory_min: String,
    #[serde(default = "default_memory_max")]
    pub memory_max: String,
    #[serde(default = "default_jvm_preset")]
    pub preset: JvmPreset,
    #[serde(default)]
    pub extra_args: Vec<String>,
}

fn default_memory_min() -> String {
    "1G".to_string()
}

fn default_memory_max() -> String {
    "2G".to_string()
}

fn default_jvm_preset() -> JvmPreset {
    JvmPreset::Aikar
}

impl Default for JvmSection {
    fn default() -> Self {
        Self {
            memory_min: default_memory_min(),
            memory_max: default_memory_max(),
            preset: default_jvm_preset(),
            extra_args: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LifecycleSection {
    #[serde(default = "default_stop_command")]
    pub stop_command: String,
    #[serde(default = "default_stop_timeout")]
    pub stop_timeout_secs: u64,
    #[serde(default = "default_ready_pattern")]
    pub ready_pattern: String,
}

fn default_stop_command() -> String {
    "stop".to_string()
}

fn default_stop_timeout() -> u64 {
    60
}

fn default_ready_pattern() -> String {
    r"Done \(.*\)!".to_string()
}

impl Default for LifecycleSection {
    fn default() -> Self {
        Self {
            stop_command: default_stop_command(),
            stop_timeout_secs: default_stop_timeout(),
            ready_pattern: default_ready_pattern(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestartPolicy {
    Never,
    Always,
    OnFailure,
}

impl std::fmt::Display for RestartPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Never => "never",
            Self::Always => "always",
            Self::OnFailure => "on-failure",
        };
        f.write_str(s)
    }
}

impl FromStr for RestartPolicy {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "never" => Ok(Self::Never),
            "always" => Ok(Self::Always),
            "on-failure" | "on_failure" => Ok(Self::OnFailure),
            other => Err(CoreError::Config(format!(
                "不支持的重启策略 '{other}'，可选值: never, always, on-failure"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestartSection {
    #[serde(default = "default_restart_policy")]
    pub policy: RestartPolicy,
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_window_secs")]
    pub window_secs: u64,
    #[serde(default = "default_backoff_secs")]
    pub backoff_secs: Vec<u64>,
}

fn default_restart_policy() -> RestartPolicy {
    RestartPolicy::OnFailure
}

fn default_max_retries() -> u32 {
    3
}

fn default_window_secs() -> u64 {
    300
}

fn default_backoff_secs() -> Vec<u64> {
    vec![5, 15, 30]
}

impl Default for RestartSection {
    fn default() -> Self {
        Self {
            policy: default_restart_policy(),
            max_retries: default_max_retries(),
            window_secs: default_window_secs(),
            backoff_secs: default_backoff_secs(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompressionKind {
    Gzip,
    Zstd,
}

impl CompressionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Gzip => "gzip",
            Self::Zstd => "zstd",
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            Self::Gzip => "tar.gz",
            Self::Zstd => "tar.zst",
        }
    }
}

impl std::fmt::Display for CompressionKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupSection {
    #[serde(default = "default_backup_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub cron: String,
    #[serde(default = "default_keep_last")]
    pub keep_last: usize,
    #[serde(default = "default_compression")]
    pub compression: CompressionKind,
    #[serde(default = "default_backup_include")]
    pub include: Vec<String>,
    #[serde(default = "default_backup_exclude")]
    pub exclude: Vec<String>,
    #[serde(default = "default_flush_timeout")]
    pub flush_timeout_secs: u64,
}

fn default_backup_enabled() -> bool {
    true
}

fn default_keep_last() -> usize {
    7
}

fn default_compression() -> CompressionKind {
    CompressionKind::Gzip
}

fn default_backup_include() -> Vec<String> {
    vec![
        "world".to_string(),
        "world_nether".to_string(),
        "world_the_end".to_string(),
        "server.properties".to_string(),
        "mcug.toml".to_string(),
    ]
}

fn default_backup_exclude() -> Vec<String> {
    vec!["*.lock".to_string(), "cache/**".to_string()]
}

fn default_flush_timeout() -> u64 {
    30
}

impl Default for BackupSection {
    fn default() -> Self {
        Self {
            enabled: default_backup_enabled(),
            cron: String::new(),
            keep_last: default_keep_last(),
            compression: default_compression(),
            include: default_backup_include(),
            exclude: default_backup_exclude(),
            flush_timeout_secs: default_flush_timeout(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModEntry {
    pub source: String,
    pub project: String,
    #[serde(default)]
    pub version_id: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub sha256: String,
}

impl ServerConfig {
    pub fn new_default(
        name: impl Into<String>,
        kind: CoreKind,
        mc_version: impl Into<String>,
        memory_min: impl Into<String>,
        memory_max: impl Into<String>,
        eula_accepted: bool,
    ) -> Self {
        let mc_version = mc_version.into();
        let java_version = recommended_java_major(&mc_version);
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            server: ServerSection {
                name: name.into(),
                workdir: ".".to_string(),
                auto_start: false,
                eula_accepted,
            },
            core: CoreSection {
                kind,
                mc_version,
                build: "latest".to_string(),
                jar: "server.jar".to_string(),
                sha256: String::new(),
            },
            java: JavaSection {
                version: java_version,
                binary: String::new(),
            },
            jvm: JvmSection {
                memory_min: memory_min.into(),
                memory_max: memory_max.into(),
                preset: JvmPreset::Aikar,
                extra_args: Vec::new(),
            },
            lifecycle: LifecycleSection::default(),
            restart: RestartSection::default(),
            backup: BackupSection::default(),
            mods: Vec::new(),
        }
    }

    pub fn load_from_dir(dir: &Path) -> CoreResult<Self> {
        let path = dir.join(CONFIG_FILENAME);
        let content = fs::read_to_string(&path)
            .map_err(|e| CoreError::Config(format!("读取 {} 失败: {e}", path.display())))?;
        let cfg: Self = toml::from_str(&content)
            .map_err(|e| CoreError::Config(format!("解析 {} 失败: {e}", path.display())))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn save_to_dir(&self, dir: &Path) -> CoreResult<()> {
        self.validate()?;
        fs::create_dir_all(dir)?;
        let path = dir.join(CONFIG_FILENAME);
        let content = toml::to_string_pretty(self)
            .map_err(|e| CoreError::Config(format!("序列化 mcug.toml 失败: {e}")))?;
        fs::write(&path, content)?;
        Ok(())
    }

    pub fn resolve_workdir(&self, config_dir: &Path) -> PathBuf {
        let wd = Path::new(&self.server.workdir);
        if wd.is_absolute() {
            wd.to_path_buf()
        } else if self.server.workdir == "." || self.server.workdir.is_empty() {
            config_dir.to_path_buf()
        } else {
            config_dir.join(wd)
        }
    }

    pub fn validate(&self) -> CoreResult<()> {
        if self.schema_version != CURRENT_SCHEMA_VERSION {
            return Err(CoreError::Config(format!(
                "不支持的 schema_version={}，当前支持 {}",
                self.schema_version, CURRENT_SCHEMA_VERSION
            )));
        }
        validate_server_name(&self.server.name)?;

        let min_bytes = parse_memory_bytes(&self.jvm.memory_min)?;
        let max_bytes = parse_memory_bytes(&self.jvm.memory_max)?;
        if min_bytes == 0 || max_bytes == 0 {
            return Err(CoreError::Config("JVM 内存必须大于 0".to_string()));
        }
        if min_bytes > max_bytes {
            return Err(CoreError::Config(format!(
                "jvm.memory_min ({}) 不能大于 jvm.memory_max ({})",
                self.jvm.memory_min, self.jvm.memory_max
            )));
        }

        if !self.lifecycle.ready_pattern.is_empty() {
            Regex::new(&self.lifecycle.ready_pattern).map_err(|e| {
                CoreError::Config(format!(
                    "lifecycle.ready_pattern 正则无效 '{}': {e}",
                    self.lifecycle.ready_pattern
                ))
            })?;
        }

        if self.lifecycle.stop_timeout_secs == 0 {
            return Err(CoreError::Config(
                "lifecycle.stop_timeout_secs 必须大于 0".to_string(),
            ));
        }

        if !self.backup.cron.trim().is_empty() {
            parse_cron_schedule(&self.backup.cron)?;
        }

        Ok(())
    }
}

/// Validates a server identifier (safe for filesystem paths & IPC).
pub fn validate_server_name(name: &str) -> CoreResult<()> {
    if name.is_empty() || name.len() > 64 {
        return Err(CoreError::Config(
            "服务器名称长度必须在 1~64 字符之间".to_string(),
        ));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(CoreError::Config(format!(
            "服务器名称 '{name}' 只能包含字母、数字、'-' 和 '_'"
        )));
    }
    Ok(())
}

/// Parse 5-field (standard Unix) or 6/7-field cron expressions using the `cron` crate.
pub fn parse_cron_schedule(expr: &str) -> CoreResult<cron::Schedule> {
    let trimmed = expr.trim();
    let fields: Vec<&str> = trimmed.split_whitespace().collect();
    let normalized = if fields.len() == 5 {
        format!("0 {trimmed}")
    } else {
        trimmed.to_string()
    };
    cron::Schedule::from_str(&normalized)
        .map_err(|e| CoreError::Config(format!("无效的 cron 表达式 '{expr}': {e}")))
}

/// Recommend required Java major version based on Minecraft version string.
pub fn recommended_java_major(mc_version: &str) -> u32 {
    let parts: Vec<u32> = mc_version
        .split('.')
        .filter_map(|p| p.parse::<u32>().ok())
        .collect();
    if parts.len() >= 2 {
        let minor = parts[1];
        let patch = parts.get(2).copied().unwrap_or(0);
        if minor >= 21 || (minor == 20 && patch >= 5) {
            return 21;
        }
        if minor >= 18 {
            return 17;
        }
        if minor == 17 {
            return 16;
        }
        return 8;
    }
    21
}

/// Registry file tracking external server directories (`$MCUGS_HOME/registry.toml`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExternalRegistry {
    #[serde(default)]
    pub servers: BTreeMap<String, PathBuf>,
}

/// Discovered server entry (directory containing `mcug.toml` + parsed config).
#[derive(Debug, Clone)]
pub struct ServerRecord {
    pub name: String,
    pub dir: PathBuf,
    pub config: ServerConfig,
}

impl ServerRecord {
    pub fn workdir(&self) -> PathBuf {
        self.config.resolve_workdir(&self.dir)
    }
}

/// Manages discovery and lookup of all registered and managed servers.
pub struct ServerRegistry;

impl ServerRegistry {
    pub fn load_external(paths: &McugsPaths) -> CoreResult<ExternalRegistry> {
        let path = paths.registry_file();
        if !path.exists() {
            return Ok(ExternalRegistry::default());
        }
        let content = fs::read_to_string(&path)?;
        toml::from_str(&content)
            .map_err(|e| CoreError::Config(format!("解析 {} 失败: {e}", path.display())))
    }

    pub fn save_external(paths: &McugsPaths, reg: &ExternalRegistry) -> CoreResult<()> {
        paths.ensure_base_dirs()?;
        let content = toml::to_string_pretty(reg)
            .map_err(|e| CoreError::Config(format!("序列化注册表失败: {e}")))?;
        fs::write(paths.registry_file(), content)?;
        Ok(())
    }

    pub fn register_external(paths: &McugsPaths, name: &str, dir: &Path) -> CoreResult<()> {
        let mut reg = Self::load_external(paths)?;
        reg.servers.insert(name.to_string(), dir.to_path_buf());
        Self::save_external(paths, &reg)
    }

    /// List all servers found in `$MCUGS_HOME/servers/*` plus external registry entries.
    pub fn list(paths: &McugsPaths) -> CoreResult<Vec<ServerRecord>> {
        let mut map: BTreeMap<String, PathBuf> = BTreeMap::new();

        let servers_dir = paths.servers_dir();
        if servers_dir.exists() {
            for entry in fs::read_dir(&servers_dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.is_dir()
                    && path.join(CONFIG_FILENAME).exists()
                    && let Some(name) = path.file_name().and_then(|n| n.to_str())
                {
                    map.insert(name.to_string(), path);
                }
            }
        }

        if let Ok(ext) = Self::load_external(paths) {
            for (name, dir) in ext.servers {
                if dir.join(CONFIG_FILENAME).exists() {
                    map.insert(name, dir);
                }
            }
        }

        let mut records = Vec::with_capacity(map.len());
        for (name, dir) in map {
            match ServerConfig::load_from_dir(&dir) {
                Ok(config) => records.push(ServerRecord {
                    name: config.server.name.clone(),
                    dir,
                    config,
                }),
                Err(err) => {
                    tracing::warn!(server = %name, error = %err, "跳过无效的服务器配置");
                }
            }
        }
        Ok(records)
    }

    pub fn get(paths: &McugsPaths, name: &str) -> CoreResult<ServerRecord> {
        let managed = paths.server_dir(name);
        if managed.join(CONFIG_FILENAME).exists() {
            let config = ServerConfig::load_from_dir(&managed)?;
            return Ok(ServerRecord {
                name: config.server.name.clone(),
                dir: managed,
                config,
            });
        }

        let ext = Self::load_external(paths)?;
        if let Some(dir) = ext.servers.get(name)
            && dir.join(CONFIG_FILENAME).exists()
        {
            let config = ServerConfig::load_from_dir(dir)?;
            return Ok(ServerRecord {
                name: config.server.name.clone(),
                dir: dir.clone(),
                config,
            });
        }

        Err(CoreError::ServerNotFound(name.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_server_config_roundtrip_and_validation() {
        let cfg =
            ServerConfig::new_default("survival", CoreKind::Paper, "1.21.4", "2G", "3G", true);
        assert!(cfg.validate().is_ok());
        assert_eq!(cfg.java.version, 21);

        let serialized = toml::to_string_pretty(&cfg).unwrap();
        let parsed: ServerConfig = toml::from_str(&serialized).unwrap();
        assert_eq!(parsed.server.name, "survival");
        assert_eq!(parsed.core.kind, CoreKind::Paper);
        assert!(parsed.validate().is_ok());
    }

    #[test]
    fn test_invalid_memory_range_fails() {
        let cfg = ServerConfig::new_default("bad", CoreKind::Paper, "1.21.4", "4G", "2G", true);
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn test_cron_5_field_validation() {
        assert!(parse_cron_schedule("0 4 * * *").is_ok());
        assert!(parse_cron_schedule("not a cron").is_err());
    }

    #[test]
    fn test_recommended_java() {
        assert_eq!(recommended_java_major("1.21.4"), 21);
        assert_eq!(recommended_java_major("1.20.6"), 21);
        assert_eq!(recommended_java_major("1.20.4"), 17);
        assert_eq!(recommended_java_major("1.16.5"), 8);
    }
}
