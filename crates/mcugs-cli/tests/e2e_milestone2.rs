use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;

const MOCK_SERVER_SCRIPT: &str = r#"#!/bin/sh
set -u
echo "[12:00:00 INFO]: Starting mock minecraft server"
echo "[12:00:00 INFO]: Done (0.050s)! For help, type \"help\""

if [ -f "auto-crash.flag" ]; then
    echo "[12:00:00 ERROR]: Auto-crashing on boot!" >&2
    exit 1
fi

while IFS= read -r line; do
    echo "$line" >> commands.log
    case "$line" in
        save-off)
            echo "[12:00:03 INFO]: Automatic saving is now disabled"
            ;;
        "save-all flush")
            echo "[12:00:03 INFO]: Saved the game"
            ;;
        save-on)
            echo "[12:00:04 INFO]: Automatic saving is now enabled"
            ;;
        crash)
            echo "[12:00:04 ERROR]: Fatal crash!" >&2
            exit 1
            ;;
        stop)
            echo "[12:00:05 INFO]: Stopping the server"
            exit 0
            ;;
        *)
            echo "[12:00:06 INFO]: Echo: $line"
            ;;
    esac
done
"#;

fn mcugs_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_mcugs"))
}

struct TestEnv {
    _tmp: TempDir,
    home: PathBuf,
    socket: PathBuf,
    mock_bin: PathBuf,
    daemon: Option<Child>,
}

impl TestEnv {
    fn new() -> Self {
        let tmp = TempDir::new().expect("create temp dir");
        let home = tmp.path().join("home");
        let socket = tmp.path().join("daemon.sock");
        let mock_bin = tmp.path().join("mock-java.sh");
        fs::write(&mock_bin, MOCK_SERVER_SCRIPT).expect("write mock script");
        fs::set_permissions(&mock_bin, fs::Permissions::from_mode(0o755)).expect("chmod mock");

        Self {
            _tmp: tmp,
            home,
            socket,
            mock_bin,
            daemon: None,
        }
    }

    fn start_daemon(&mut self) {
        let child = Command::new(mcugs_bin())
            .args([
                "--home",
                self.home.to_str().unwrap(),
                "--socket",
                self.socket.to_str().unwrap(),
                "daemon",
                "--foreground",
                "--no-autostart",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn daemon");
        self.daemon = Some(child);

        for _ in 0..50 {
            if self.socket.exists() {
                std::thread::sleep(Duration::from_millis(50));
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("daemon socket did not appear");
    }

    fn run_cli(&self, extra_args: &[&str]) -> std::process::Output {
        Command::new(mcugs_bin())
            .arg("--home")
            .arg(&self.home)
            .arg("--socket")
            .arg(&self.socket)
            .args(extra_args)
            .output()
            .expect("run mcugs cli")
    }

    fn init_mock_server(&self, name: &str) -> PathBuf {
        let out = self.run_cli(&[
            "init",
            name,
            "--core",
            "custom",
            "--mc",
            "1.21.4",
            "--mem",
            "512M",
            "--min-mem",
            "256M",
            "--preset",
            "none",
            "--java-bin",
            self.mock_bin.to_str().unwrap(),
            "--eula",
            "--skip-download",
            "--yes",
            "--json",
        ]);
        assert!(out.status.success());
        let dir = self.home.join("servers").join(name);
        fs::write(dir.join("server.jar"), b"dummy-jar").unwrap();
        dir
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        if let Some(mut child) = self.daemon.take() {
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
            }
            let _ = child.wait();
        }
    }
}

#[test]
fn test_hot_backup_command_sequence_failure_save_on_and_restore() {
    let mut env = TestEnv::new();
    let dir = env.init_mock_server("baktest");
    fs::create_dir_all(dir.join("world")).unwrap();
    fs::write(dir.join("world/level.dat"), b"world-v1").unwrap();
    fs::write(
        dir.join("server.properties"),
        "# comment\nserver-port=25565\n",
    )
    .unwrap();

    env.start_daemon();

    let start = env.run_cli(&["start", "baktest", "--wait", "--timeout", "10"]);
    assert!(start.status.success());

    // 1. Hot backup while running
    let bak = env.run_cli(&["backup", "create", "baktest", "--tag", "hot1", "--json"]);
    assert!(
        bak.status.success(),
        "backup failed: {}",
        String::from_utf8_lossy(&bak.stderr)
    );
    let bak_json: Value = serde_json::from_slice(&bak.stdout).unwrap();
    let archive_name = bak_json["filename"].as_str().unwrap().to_string();

    // Verify exact order: save-off -> save-all flush -> save-on
    std::thread::sleep(Duration::from_millis(100));
    let cmds: Vec<String> = fs::read_to_string(dir.join("commands.log"))
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(cmds, vec!["save-off", "save-all flush", "save-on"]);

    // 2. Verify save-on STILL runs even if archiving fails (broken include list)
    fs::write(dir.join("commands.log"), "").unwrap();
    let orig_cfg = mcugs_core::config::ServerConfig::load_from_dir(&dir).unwrap();
    let mut broken_cfg = orig_cfg.clone();
    broken_cfg.backup.include = vec!["nonexistent_world_dir".to_string()];
    broken_cfg.save_to_dir(&dir).unwrap();

    let fail_bak = env.run_cli(&["backup", "create", "baktest", "--json"]);
    assert!(
        !fail_bak.status.success(),
        "expected backup failure when include paths do not exist"
    );
    std::thread::sleep(Duration::from_millis(100));
    let fail_cmds: Vec<String> = fs::read_to_string(dir.join("commands.log"))
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(
        fail_cmds,
        vec!["save-off", "save-all flush", "save-on"],
        "save-on MUST execute even when archiving fails!"
    );

    // Restore valid config
    orig_cfg.save_to_dir(&dir).unwrap();

    // 3. Restore MUST fail while server is running
    let bad_restore = env.run_cli(&[
        "backup",
        "restore",
        "baktest",
        &archive_name,
        "--yes",
        "--json",
    ]);
    assert!(!bad_restore.status.success());

    // 4. Stop server, mutate world, then restore cleanly
    assert!(env.run_cli(&["stop", "baktest"]).status.success());
    fs::write(dir.join("world/level.dat"), b"world-corrupted").unwrap();

    let ok_restore = env.run_cli(&[
        "backup",
        "restore",
        "baktest",
        &archive_name,
        "--yes",
        "--json",
    ]);
    assert!(
        ok_restore.status.success(),
        "restore failed: {}",
        String::from_utf8_lossy(&ok_restore.stderr)
    );
    assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"world-v1");

    // Verify backup list and prune
    let list_out = env.run_cli(&["backup", "list", "baktest", "--json"]);
    assert!(list_out.status.success());
    let list_json: Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(list_json.as_array().unwrap().len(), 2); // hot1 + pre-restore snapshot

    let prune_out = env.run_cli(&["backup", "prune", "baktest", "--keep-last", "1", "--json"]);
    assert!(prune_out.status.success());
    let prune_json: Value = serde_json::from_slice(&prune_out.stdout).unwrap();
    assert_eq!(prune_json["kept"], 1);
    assert_eq!(prune_json["deleted"].as_array().unwrap().len(), 1);
}

#[test]
fn test_crash_auto_restart_and_circuit_breaker() {
    let mut env = TestEnv::new();
    let dir = env.init_mock_server("crasher");

    // Configure fast backoff (0s) and max_retries = 2 so circuit breaker triggers quickly
    let mut cfg = mcugs_core::config::ServerConfig::load_from_dir(&dir).unwrap();
    cfg.restart.max_retries = 2;
    cfg.restart.backoff_secs = vec![0, 0];
    cfg.save_to_dir(&dir).unwrap();

    // Enable auto-crash on boot so it crashes repeatedly until circuit breaker trips
    fs::write(dir.join("auto-crash.flag"), b"1").unwrap();

    env.start_daemon();

    let start = env.run_cli(&["start", "crasher", "--json"]);
    assert!(start.status.success());

    // Wait up to 5s for 2 restarts + 3rd crash to trip circuit breaker into `crashed`
    let mut final_json = Value::Null;
    for _ in 0..50 {
        let st = env.run_cli(&["status", "crasher", "--json"]);
        if st.status.success() {
            let v: Value = serde_json::from_slice(&st.stdout).unwrap();
            if v["status"] == "crashed" {
                final_json = v;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    assert_eq!(
        final_json["status"], "crashed",
        "server should enter crashed state after exceeding max_retries: {final_json}"
    );
    assert_eq!(
        final_json["restart_count"], 2,
        "expected exactly 2 auto-restarts before circuit breaker tripped"
    );
}

#[test]
fn test_config_doctor_service_and_metrics() {
    let mut env = TestEnv::new();
    let dir = env.init_mock_server("ops");

    // Write commented server.properties
    fs::write(
        dir.join("server.properties"),
        "# My Server\nonline-mode=true\n\nserver-port=25565\n",
    )
    .unwrap();

    // Test lossless server.properties edit
    assert!(
        env.run_cli(&["config", "set", "ops", "online-mode", "false"])
            .status
            .success()
    );
    let get_out = env.run_cli(&["config", "get", "ops", "online-mode"]);
    assert_eq!(String::from_utf8_lossy(&get_out.stdout).trim(), "false");
    let raw_props = fs::read_to_string(dir.join("server.properties")).unwrap();
    assert!(raw_props.contains("# My Server"));
    assert!(raw_props.contains("\n\nserver-port=25565"));

    // Test mcug.toml dot-key edit
    assert!(
        env.run_cli(&["config", "set", "ops", "jvm.memory_max", "1G"])
            .status
            .success()
    );
    let get_toml = env.run_cli(&["config", "get", "ops", "jvm.memory_max"]);
    assert_eq!(String::from_utf8_lossy(&get_toml.stdout).trim(), "1G");

    // Start daemon & server, check ps metrics + no ANSI escapes in non-TTY output
    env.start_daemon();
    assert!(
        env.run_cli(&["start", "ops", "--wait", "--timeout", "10"])
            .status
            .success()
    );

    let ps_plain = env.run_cli(&["ps"]);
    assert!(ps_plain.status.success());
    let plain_str = String::from_utf8_lossy(&ps_plain.stdout);
    assert!(
        !plain_str.contains("\x1b["),
        "non-TTY ps output must not contain ANSI escape codes"
    );

    let ps_json_out = env.run_cli(&["ps", "--json"]);
    let ps_json: Value = serde_json::from_slice(&ps_json_out.stdout).unwrap();
    assert!(ps_json[0]["memory_rss_bytes"].as_u64().unwrap_or(0) > 0);
    assert!(ps_json[0]["uptime_secs"].as_u64().is_some());

    // Doctor --json
    let doc_out = env.run_cli(&["doctor", "--json"]);
    assert!(doc_out.status.success());
    let doc_json: Value = serde_json::from_slice(&doc_out.stdout).unwrap();
    assert!(doc_json["checks"].as_array().unwrap().len() >= 7);

    // Service install --dry-run --json
    let svc_out = env.run_cli(&["service", "install", "--dry-run", "--json"]);
    assert!(svc_out.status.success());
    let svc_json: Value = serde_json::from_slice(&svc_out.stdout).unwrap();
    assert!(svc_json["content"].as_str().unwrap().contains("User=mcugs"));
    assert!(
        svc_json["content"]
            .as_str()
            .unwrap()
            .contains("Restart=always")
    );
}
