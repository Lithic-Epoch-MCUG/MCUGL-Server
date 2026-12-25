use std::path::{Path, PathBuf};

/// Options for rendering a `systemd` unit file for `mcugs daemon`.
#[derive(Debug, Clone)]
pub struct SystemdServiceSpec {
    pub binary_path: PathBuf,
    pub home_dir: PathBuf,
    pub socket_path: PathBuf,
    pub user_mode: bool,
    pub service_user: String,
    pub service_group: String,
    pub timeout_stop_secs: u64,
}

impl SystemdServiceSpec {
    pub fn unit_file_path(&self) -> PathBuf {
        if self.user_mode {
            if let Some(cfg) = dirs::config_dir() {
                cfg.join("systemd/user/mcugs.service")
            } else {
                PathBuf::from(".config/systemd/user/mcugs.service")
            }
        } else {
            PathBuf::from("/etc/systemd/system/mcugs.service")
        }
    }

    pub fn render_unit(&self) -> String {
        let mut out = String::new();
        out.push_str("[Unit]\n");
        out.push_str("Description=MCUGServer (mcugs) Minecraft Server Daemon\n");
        out.push_str("After=network-online.target\n");
        out.push_str("Wants=network-online.target\n\n");

        out.push_str("[Service]\n");
        out.push_str("Type=simple\n");
        if !self.user_mode {
            out.push_str(&format!("User={}\n", self.service_user));
            out.push_str(&format!("Group={}\n", self.service_group));
            out.push_str("RuntimeDirectory=mcugs\n");
            out.push_str("RuntimeDirectoryMode=0750\n");
            out.push_str("StateDirectory=mcugs\n");
            out.push_str("NoNewPrivileges=true\n");
        }
        out.push_str(&format!(
            "Environment=MCUGS_HOME={}\n",
            self.home_dir.display()
        ));
        out.push_str(&format!(
            "Environment=MCUGS_SOCKET={}\n",
            self.socket_path.display()
        ));
        out.push_str(&format!(
            "ExecStart={} daemon --foreground\n",
            self.binary_path.display()
        ));
        out.push_str("Restart=always\n");
        out.push_str("RestartSec=5\n");
        out.push_str(&format!("TimeoutStopSec={}\n", self.timeout_stop_secs));
        out.push_str("KillSignal=SIGTERM\n");
        out.push_str("LimitNOFILE=65536\n\n");

        out.push_str("[Install]\n");
        if self.user_mode {
            out.push_str("WantedBy=default.target\n");
        } else {
            out.push_str("WantedBy=multi-user.target\n");
        }
        out
    }
}

pub fn default_system_home(custom_home: Option<&Path>) -> PathBuf {
    custom_home
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/mcugs"))
}

pub fn default_system_socket(custom_socket: Option<&Path>) -> PathBuf {
    custom_socket
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/mcugs/daemon.sock"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_render_system_and_user_units() {
        let sys_spec = SystemdServiceSpec {
            binary_path: PathBuf::from("/usr/local/bin/mcugs"),
            home_dir: PathBuf::from("/var/lib/mcugs"),
            socket_path: PathBuf::from("/run/mcugs/daemon.sock"),
            user_mode: false,
            service_user: "mcugs".into(),
            service_group: "mcugs".into(),
            timeout_stop_secs: 90,
        };
        let unit = sys_spec.render_unit();
        assert!(unit.contains("User=mcugs"));
        assert!(unit.contains("Restart=always"));
        assert!(unit.contains("TimeoutStopSec=90"));
        assert!(unit.contains("WantedBy=multi-user.target"));

        let user_spec = SystemdServiceSpec {
            user_mode: true,
            ..sys_spec
        };
        let user_unit = user_spec.render_unit();
        assert!(!user_unit.contains("User=mcugs"));
        assert!(user_unit.contains("WantedBy=default.target"));
    }
}
