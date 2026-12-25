use std::env;
use std::path::{Path, PathBuf};

/// Resolved filesystem layout for MCUGServer.
#[derive(Debug, Clone)]
pub struct McugsPaths {
    pub home: PathBuf,
    pub socket: PathBuf,
}

impl McugsPaths {
    /// Resolve `home` and `socket` from CLI overrides, environment variables, and defaults.
    pub fn resolve(home_override: Option<&Path>, socket_override: Option<&Path>) -> Self {
        let home = home_override
            .map(PathBuf::from)
            .or_else(|| {
                env::var_os("MCUGS_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(default_home_dir);

        let socket = socket_override
            .map(PathBuf::from)
            .or_else(|| {
                env::var_os("MCUGS_SOCKET")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(default_socket_path);

        Self { home, socket }
    }

    pub fn config_file(&self) -> PathBuf {
        self.home.join("config.toml")
    }

    pub fn registry_file(&self) -> PathBuf {
        self.home.join("registry.toml")
    }

    pub fn runtimes_dir(&self) -> PathBuf {
        self.home.join("runtimes")
    }

    pub fn java_runtime_dir(&self, major: u32) -> PathBuf {
        self.runtimes_dir().join(format!("java-{major}"))
    }

    pub fn servers_dir(&self) -> PathBuf {
        self.home.join("servers")
    }

    pub fn server_dir(&self, name: &str) -> PathBuf {
        self.servers_dir().join(name)
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.home.join("backups")
    }

    pub fn server_backups_dir(&self, name: &str) -> PathBuf {
        self.backups_dir().join(name)
    }

    pub fn ensure_base_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.home)?;
        std::fs::create_dir_all(self.runtimes_dir())?;
        std::fs::create_dir_all(self.servers_dir())?;
        std::fs::create_dir_all(self.backups_dir())?;
        Ok(())
    }
}

fn default_home_dir() -> PathBuf {
    if let Some(data_dir) = dirs::data_local_dir() {
        data_dir.join("mcugs")
    } else if let Some(home) = dirs::home_dir() {
        home.join(".local/share/mcugs")
    } else {
        PathBuf::from("/var/lib/mcugs")
    }
}

fn default_socket_path() -> PathBuf {
    if let Some(runtime_dir) = env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        PathBuf::from(runtime_dir).join("mcugs/daemon.sock")
    } else {
        PathBuf::from("/run/mcugs/daemon.sock")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_paths_override() {
        let paths = McugsPaths::resolve(
            Some(Path::new("/tmp/mcugs-home")),
            Some(Path::new("/tmp/mcugs.sock")),
        );
        assert_eq!(paths.home, PathBuf::from("/tmp/mcugs-home"));
        assert_eq!(paths.socket, PathBuf::from("/tmp/mcugs.sock"));
        assert_eq!(
            paths.server_dir("survival"),
            PathBuf::from("/tmp/mcugs-home/servers/survival")
        );
        assert_eq!(
            paths.java_runtime_dir(21),
            PathBuf::from("/tmp/mcugs-home/runtimes/java-21")
        );
    }
}
