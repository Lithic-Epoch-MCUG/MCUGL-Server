use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

const MOCK_SERVER_SCRIPT: &str = r#"#!/bin/sh
set -u
IGNORE_STOP=0
echo "[12:00:00 INFO]: Starting mock minecraft server (args: $*)"
echo "[12:00:00 INFO]: Done (0.123s)! For help, type \"help\""

while IFS= read -r line; do
    echo "$line" >> commands.log
    case "$line" in
        list)
            echo "[12:00:01 INFO]: There are 2 of a max of 20 players online: Steve, Alex"
            ;;
        say\ *)
            msg="${line#say }"
            echo "[12:00:02 INFO]: [Server] $msg"
            ;;
        save-off)
            echo "[12:00:03 INFO]: Automatic saving is now disabled"
            ;;
        "save-all flush")
            echo "[12:00:03 INFO]: Saved the game"
            ;;
        save-on)
            echo "[12:00:04 INFO]: Automatic saving is now enabled"
            ;;
        hang)
            IGNORE_STOP=1
            echo "[12:00:04 WARN]: Entering hang mode"
            ;;
        crash)
            echo "[12:00:04 ERROR]: Simulated fatal crash!" >&2
            exit 42
            ;;
        stop)
            if [ "$IGNORE_STOP" -eq 1 ]; then
                echo "[12:00:05 WARN]: Ignoring stop because hang mode is active"
            else
                echo "[12:00:05 INFO]: Stopping the server"
                sleep 0.1
                echo "[12:00:05 INFO]: ThreadedAnvilChunkStorage: All dimensions are saved"
                exit 0
            fi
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
        panic!("daemon socket did not appear at {}", self.socket.display());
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
        assert!(
            out.status.success(),
            "init failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let dir = self.home.join("servers").join(name);
        // Touch a dummy server.jar
        fs::write(dir.join("server.jar"), b"dummy-jar").unwrap();
        dir
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        if let Some(mut child) = self.daemon.take() {
            // Send SIGTERM so daemon cleans up child processes gracefully
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
            }
            let _ = child.wait();
        }
    }
}

#[test]
fn test_daemon_unavailable_exit_code_3() {
    let env = TestEnv::new();
    let out = env.run_cli(&["ps", "--json"]);
    assert_eq!(out.status.code(), Some(3));
}

#[test]
fn test_milestone1_lifecycle_exec_logs_and_graceful_shutdown() {
    let mut env = TestEnv::new();
    let server_dir = env.init_mock_server("survival");
    env.start_daemon();

    // 1. Start server and wait for ready_pattern ("Done (...s)!")
    let start = env.run_cli(&["start", "survival", "--wait", "--timeout", "10", "--json"]);
    assert!(
        start.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&start.stderr)
    );
    let start_json: Value = serde_json::from_slice(&start.stdout).unwrap();
    assert_eq!(start_json["status"], "running");
    assert!(start_json["pid"].as_u64().is_some());

    // 2. ps should show running
    let ps = env.run_cli(&["ps", "--json"]);
    assert!(ps.status.success());
    let ps_json: Value = serde_json::from_slice(&ps.stdout).unwrap();
    assert_eq!(ps_json.as_array().unwrap().len(), 1);
    assert_eq!(ps_json[0]["name"], "survival");
    assert_eq!(ps_json[0]["status"], "running");

    // 3. exec "list" should return mock server's player count output
    let exec = env.run_cli(&["exec", "survival", "--wait-ms", "400", "--json", "list"]);
    assert!(exec.status.success());
    let exec_json: Value = serde_json::from_slice(&exec.stdout).unwrap();
    let lines: Vec<&str> = exec_json["output"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["line"].as_str())
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("There are 2 of a max of 20 players")),
        "unexpected exec output: {lines:?}"
    );

    // 4. logs --grep should filter accurately
    let logs = env.run_cli(&["logs", "survival", "-n", "50", "--grep", "Steve", "--json"]);
    assert!(logs.status.success());
    let logs_json: Value = serde_json::from_slice(&logs.stdout).unwrap();
    assert!(
        !logs_json["entries"].as_array().unwrap().is_empty(),
        "expected grep matches"
    );

    // 5. restart should stop cleanly and spawn a new PID
    let old_pid = start_json["pid"].as_u64().unwrap();
    let restart = env.run_cli(&["restart", "survival", "--wait", "--timeout", "10", "--json"]);
    assert!(restart.status.success());
    let restart_json: Value = serde_json::from_slice(&restart.stdout).unwrap();
    assert_eq!(restart_json["status"], "running");
    assert_ne!(restart_json["pid"].as_u64().unwrap(), old_pid);

    // 6. Graceful stop
    let stop = env.run_cli(&["stop", "survival", "--json"]);
    assert!(stop.status.success());
    let st = env.run_cli(&["status", "survival", "--json"]);
    let st_json: Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(st_json["status"], "stopped");

    // Verify mock server received "stop"
    let cmds = fs::read_to_string(server_dir.join("commands.log")).unwrap();
    assert!(cmds.lines().any(|l| l == "stop"));
}

#[test]
fn test_stop_timeout_escalates_to_signal() {
    let mut env = TestEnv::new();
    let server_dir = env.init_mock_server("hung");

    // Lower stop_timeout_secs to 1s for fast testing
    let cfg_path = server_dir.join("mcug.toml");
    let content = fs::read_to_string(&cfg_path).unwrap();
    let updated = content.replace("stop_timeout_secs = 60", "stop_timeout_secs = 1");
    fs::write(&cfg_path, updated).unwrap();

    env.start_daemon();
    let start = env.run_cli(&["start", "hung", "--wait", "--timeout", "10"]);
    assert!(start.status.success());

    // Put mock server into hang mode (ignores `stop` command)
    let exec = env.run_cli(&["exec", "hung", "--wait-ms", "300", "hang"]);
    assert!(exec.status.success());

    // Stop should escalate to SIGTERM and finish cleanly
    let stop = env.run_cli(&["stop", "hung"]);
    assert!(
        stop.status.success(),
        "stop failed: {}",
        String::from_utf8_lossy(&stop.stderr)
    );

    let st = env.run_cli(&["status", "hung", "--json"]);
    let st_json: Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(st_json["status"], "stopped");
}

#[tokio::test]
async fn test_attach_ipc_stream_and_detach_keeps_server_running() {
    let mut env = TestEnv::new();
    env.init_mock_server("streamtest");
    env.start_daemon();

    let start = env.run_cli(&["start", "streamtest", "--wait", "--timeout", "10"]);
    assert!(start.status.success());

    // Simulate attach client over Unix socket: attach -> send stdin -> receive live broadcast -> disconnect
    let stream = UnixStream::connect(&env.socket).await.unwrap();
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();

    let attach_req =
        r#"{"id":1,"method":"server.attach","params":{"name":"streamtest","history_lines":50}}"#;
    write_half
        .write_all(format!("{attach_req}\n").as_bytes())
        .await
        .unwrap();

    // First frame MUST be the response for id=1
    let first = lines.next_line().await.unwrap().unwrap();
    let first_val: Value = serde_json::from_str(&first).unwrap();
    assert_eq!(first_val["id"], 1);
    assert_eq!(first_val["ok"], true);

    // Send a live command via server.stdin over the same socket
    let stdin_req = r#"{"id":2,"method":"server.stdin","params":{"name":"streamtest","line":"say hello-attach"}}"#;
    write_half
        .write_all(format!("{stdin_req}\n").as_bytes())
        .await
        .unwrap();

    // Wait until we observe the echoed "[Server] hello-attach" log event
    let mut saw_echo = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(Some(frame_line))) =
            tokio::time::timeout(Duration::from_millis(500), lines.next_line()).await
            && frame_line.contains("[Server] hello-attach")
        {
            saw_echo = true;
            break;
        }
    }
    assert!(saw_echo, "did not receive live log event during attach");

    // Detach by dropping socket connection
    drop(lines);
    drop(write_half);

    // Verify server is still running after detach!
    let st = env.run_cli(&["status", "streamtest", "--json"]);
    let st_json: Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(st_json["status"], "running");

    // Verify daemon SIGTERM gracefully stops running servers
    if let Some(mut daemon) = env.daemon.take() {
        unsafe {
            libc::kill(daemon.id() as libc::pid_t, libc::SIGTERM);
        }
        let status = daemon.wait().unwrap();
        assert!(status.success());
    }
    assert!(
        !Path::new(&env.socket).exists(),
        "daemon should clean up socket on graceful exit"
    );
}
