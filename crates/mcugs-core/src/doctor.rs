use std::collections::HashMap;
use std::env;
use std::ffi::CString;
use std::net::TcpListener;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};
use tokio::net::UnixStream;

use crate::config::{GlobalConfig, ServerRegistry};
use crate::java::list_java_installations;
use crate::jvm::{format_bytes_human, read_host_memory, recommend_memory};
use crate::paths::McugsPaths;
use crate::properties::read_server_port;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub id: String,
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub checks: Vec<DoctorCheck>,
}

/// Run full host environment health checks for cloud Minecraft deployment.
pub async fn run_doctor(paths: &McugsPaths) -> DoctorReport {
    let mut checks = Vec::new();

    // 1. Memory & Swap
    checks.push(check_memory());

    // 2. Disk free space on $MCUGS_HOME
    checks.push(check_disk_space(&paths.home));

    // 3. Java runtimes
    checks.push(check_java(paths));

    // 4. Root user security check
    checks.push(check_non_root());

    // 5. Server ports conflict / occupancy
    checks.push(check_server_ports(paths));

    // 6. Proxy configuration
    checks.push(check_proxy(paths));

    // 7. Systemd availability
    checks.push(check_systemd());

    // 8. Daemon socket reachability
    checks.push(check_daemon_socket(&paths.socket).await);

    let ok = checks.iter().all(|c| c.status != CheckStatus::Fail);
    DoctorReport { ok, checks }
}

fn check_memory() -> DoctorCheck {
    match read_host_memory() {
        Ok(mem) => {
            let rec = recommend_memory(mem.total_bytes);
            let avail_mb = mem.available_bytes / (1024 * 1024);
            let detail = format!(
                "总内存 {}, 可用 {}, Swap {} (推荐单服安全上限 {})",
                format_bytes_human(mem.total_bytes),
                format_bytes_human(mem.available_bytes),
                format_bytes_human(mem.swap_total_bytes),
                format_bytes_human(rec.safe_max_bytes),
            );
            if avail_mb < 768 {
                DoctorCheck {
                    id: "memory".into(),
                    name: "物理内存与 Swap".into(),
                    status: CheckStatus::Warn,
                    detail,
                    suggestion: Some(
                        "当前可用内存偏低 (< 768 MiB)，建议释放内存或配置 Swap 防止 OOM Killer"
                            .into(),
                    ),
                }
            } else if mem.swap_total_bytes == 0 && mem.total_bytes < 4 * 1024 * 1024 * 1024 {
                DoctorCheck {
                    id: "memory".into(),
                    name: "物理内存与 Swap".into(),
                    status: CheckStatus::Warn,
                    detail,
                    suggestion: Some(
                        "小内存机型未启用 Swap，建议创建 2G Swap 分区/文件兜底防 OOM".into(),
                    ),
                }
            } else {
                DoctorCheck {
                    id: "memory".into(),
                    name: "物理内存与 Swap".into(),
                    status: CheckStatus::Ok,
                    detail,
                    suggestion: None,
                }
            }
        }
        Err(err) => DoctorCheck {
            id: "memory".into(),
            name: "物理内存与 Swap".into(),
            status: CheckStatus::Warn,
            detail: format!("无法读取 /proc/meminfo: {err}"),
            suggestion: None,
        },
    }
}

fn check_disk_space(home: &Path) -> DoctorCheck {
    let target = if home.exists() {
        home
    } else {
        home.parent()
            .filter(|p| p.exists())
            .unwrap_or(Path::new("/"))
    };

    match statvfs_bytes(target) {
        Some((avail, total)) => {
            let detail = format!(
                "{} 所在分区剩余 {} / 总计 {}",
                target.display(),
                format_bytes_human(avail),
                format_bytes_human(total)
            );
            const GIB: u64 = 1024 * 1024 * 1024;
            if avail < 2 * GIB {
                DoctorCheck {
                    id: "disk".into(),
                    name: "磁盘剩余空间".into(),
                    status: CheckStatus::Fail,
                    detail,
                    suggestion: Some("可用磁盘空间不足 2 GiB，请清理旧日志或运行 `mcugs backup prune` 清理旧备份".into()),
                }
            } else if avail < 5 * GIB {
                DoctorCheck {
                    id: "disk".into(),
                    name: "磁盘剩余空间".into(),
                    status: CheckStatus::Warn,
                    detail,
                    suggestion: Some(
                        "可用磁盘空间不足 5 GiB，注意控制备份保留份数 (backup.keep_last)".into(),
                    ),
                }
            } else {
                DoctorCheck {
                    id: "disk".into(),
                    name: "磁盘剩余空间".into(),
                    status: CheckStatus::Ok,
                    detail,
                    suggestion: None,
                }
            }
        }
        None => DoctorCheck {
            id: "disk".into(),
            name: "磁盘剩余空间".into(),
            status: CheckStatus::Warn,
            detail: format!("无法查询 {} 的磁盘空间", target.display()),
            suggestion: None,
        },
    }
}

fn statvfs_bytes(path: &Path) -> Option<(u64, u64)> {
    let cpath = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let frsize = if stat.f_frsize > 0 {
        stat.f_frsize
    } else {
        stat.f_bsize
    };
    let avail = stat.f_bavail.saturating_mul(frsize);
    let total = stat.f_blocks.saturating_mul(frsize);
    Some((avail, total))
}

fn check_java(paths: &McugsPaths) -> DoctorCheck {
    let list = list_java_installations(paths);
    if list.is_empty() {
        DoctorCheck {
            id: "java".into(),
            name: "Java 运行时".into(),
            status: CheckStatus::Warn,
            detail: "未检测到任何已安装的 Java".into(),
            suggestion: Some("运行 `mcugs java install 21` 自动下载并校验 Temurin JDK 21".into()),
        }
    } else {
        let summary = list
            .iter()
            .map(|j| format!("Java {} ({})", j.major, j.version_string))
            .collect::<Vec<_>>()
            .join(", ");
        let has_21 = list.iter().any(|j| j.major >= 21);
        DoctorCheck {
            id: "java".into(),
            name: "Java 运行时".into(),
            status: if has_21 {
                CheckStatus::Ok
            } else {
                CheckStatus::Warn
            },
            detail: format!("已发现: {summary}"),
            suggestion: if has_21 {
                None
            } else {
                Some("Minecraft 1.20.5+ 需要 Java 21，建议运行 `mcugs java install 21`".into())
            },
        }
    }
}

fn check_non_root() -> DoctorCheck {
    let euid = unsafe { libc::geteuid() };
    if euid == 0 {
        DoctorCheck {
            id: "user".into(),
            name: "运行权限安全".into(),
            status: CheckStatus::Warn,
            detail: "当前以 root (uid=0) 运行".into(),
            suggestion: Some(
                "生产环境请勿以 root 直接运行 Minecraft 服务端，建议使用 `mcugs service install` 创建低权 `mcugs` 用户托管".into(),
            ),
        }
    } else {
        DoctorCheck {
            id: "user".into(),
            name: "运行权限安全".into(),
            status: CheckStatus::Ok,
            detail: format!("当前以非 root 用户运行 (euid={euid})"),
            suggestion: None,
        }
    }
}

fn check_server_ports(paths: &McugsPaths) -> DoctorCheck {
    let records = ServerRegistry::list(paths).unwrap_or_default();
    if records.is_empty() {
        let default_free = TcpListener::bind(("0.0.0.0", 25565)).is_ok();
        return DoctorCheck {
            id: "ports".into(),
            name: "服务端端口检查".into(),
            status: if default_free {
                CheckStatus::Ok
            } else {
                CheckStatus::Warn
            },
            detail: if default_free {
                "默认端口 25565 当前空闲".into()
            } else {
                "默认端口 25565 已被占用".into()
            },
            suggestion: if default_free {
                None
            } else {
                Some(
                    "初始化新服后可使用 `mcugs config set <name> server-port <新端口>` 避开冲突"
                        .into(),
                )
            },
        };
    }

    let mut port_map: HashMap<u16, Vec<String>> = HashMap::new();
    for rec in records {
        let port = read_server_port(&rec.workdir());
        port_map.entry(port).or_default().push(rec.name);
    }

    let mut conflicts = Vec::new();
    for (port, names) in &port_map {
        if names.len() > 1 {
            conflicts.push(format!("端口 {port} 被多个实例共用: {}", names.join(", ")));
        }
    }

    if conflicts.is_empty() {
        DoctorCheck {
            id: "ports".into(),
            name: "服务端端口检查".into(),
            status: CheckStatus::Ok,
            detail: format!("已检查 {} 个端口配置，无实例间端口冲突", port_map.len()),
            suggestion: None,
        }
    } else {
        DoctorCheck {
            id: "ports".into(),
            name: "服务端端口检查".into(),
            status: CheckStatus::Warn,
            detail: conflicts.join("; "),
            suggestion: Some(
                "使用 `mcugs config set <name> server-port <端口>` 为冲突实例分配独立端口".into(),
            ),
        }
    }
}

fn check_proxy(paths: &McugsPaths) -> DoctorCheck {
    let env_proxy = env::var("HTTPS_PROXY")
        .or_else(|_| env::var("https_proxy"))
        .or_else(|_| env::var("HTTP_PROXY"))
        .or_else(|_| env::var("http_proxy"))
        .or_else(|_| env::var("ALL_PROXY"))
        .ok();
    let cfg_proxy = GlobalConfig::load(paths)
        .ok()
        .map(|c| c.network.proxy)
        .filter(|s| !s.trim().is_empty());

    let detail = match (cfg_proxy, env_proxy) {
        (Some(p), _) => format!("config.toml 已配置代理: {p}"),
        (None, Some(p)) => format!("检测到环境变量代理: {p}"),
        (None, None) => "未配置代理（直连模式）".into(),
    };

    DoctorCheck {
        id: "proxy".into(),
        name: "网络代理配置".into(),
        status: CheckStatus::Ok,
        detail,
        suggestion: None,
    }
}

fn check_systemd() -> DoctorCheck {
    let has_systemd_dir = Path::new("/run/systemd/system").exists();
    let systemctl_ok = Command::new("systemctl")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());

    if has_systemd_dir && systemctl_ok {
        DoctorCheck {
            id: "systemd".into(),
            name: "systemd 服务管理".into(),
            status: CheckStatus::Ok,
            detail: "systemd 运行正常，可使用 `mcugs service install` 注册开机自启".into(),
            suggestion: None,
        }
    } else {
        DoctorCheck {
            id: "systemd".into(),
            name: "systemd 服务管理".into(),
            status: CheckStatus::Warn,
            detail: "当前环境未启用 systemd（常见于容器或未开启 systemd 的 WSL）".into(),
            suggestion: Some("可使用 `mcugs daemon --foreground` 手动前台/后台启动守护进程".into()),
        }
    }
}

async fn check_daemon_socket(socket: &Path) -> DoctorCheck {
    if UnixStream::connect(socket).await.is_ok() {
        DoctorCheck {
            id: "daemon".into(),
            name: "Daemon 守护进程".into(),
            status: CheckStatus::Ok,
            detail: format!("Daemon 正在运行且可连接 ({})", socket.display()),
            suggestion: None,
        }
    } else {
        DoctorCheck {
            id: "daemon".into(),
            name: "Daemon 守护进程".into(),
            status: CheckStatus::Warn,
            detail: format!("未连接到 Daemon ({})", socket.display()),
            suggestion: Some(
                "运行 `mcugs daemon --foreground` 或 `mcugs service install` 启动守护进程".into(),
            ),
        }
    }
}
