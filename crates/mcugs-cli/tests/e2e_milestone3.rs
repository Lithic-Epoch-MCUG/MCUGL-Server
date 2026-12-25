use std::fs;
use std::path::PathBuf;
use std::process::Command;

use mcugs_core::config::{ModEntry, ServerConfig};
use mcugs_core::cores::backup_existing_core_jar;
use mcugs_core::http::compute_file_sha256;
use serde_json::Value;
use tempfile::TempDir;

fn mcugs_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_mcugs"))
}

fn run_cli(home: &PathBuf, socket: &PathBuf, args: &[&str]) -> std::process::Output {
    Command::new(mcugs_bin())
        .arg("--home")
        .arg(home)
        .arg("--socket")
        .arg(socket)
        .args(args)
        .output()
        .expect("run mcugs")
}

#[test]
fn test_completions_bash_zsh_fish() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let socket = tmp.path().join("daemon.sock");

    for shell in ["bash", "zsh", "fish"] {
        let out = run_cli(&home, &socket, &["completions", shell]);
        assert!(
            out.status.success(),
            "completions {shell} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("mcugs"),
            "completions {shell} output missing binary name"
        );
    }
}

#[test]
fn test_core_rollback_and_mod_list_remove_cli() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let socket = tmp.path().join("daemon.sock");

    let init = run_cli(
        &home,
        &socket,
        &[
            "init",
            "paper1",
            "--core",
            "paper",
            "--mc",
            "1.21.4",
            "--mem",
            "1G",
            "--min-mem",
            "512M",
            "--eula",
            "--skip-download",
            "--yes",
            "--json",
        ],
    );
    assert!(init.status.success());

    let dir = home.join("servers/paper1");
    let jar = dir.join("server.jar");
    fs::write(&jar, b"paper-build-100-bytes").unwrap();

    let mut cfg = ServerConfig::load_from_dir(&dir).unwrap();
    cfg.core.build = "100".to_string();
    cfg.core.sha256 = compute_file_sha256(&jar).unwrap();
    cfg.save_to_dir(&dir).unwrap();

    let rec = mcugs_core::config::ServerRecord {
        name: "paper1".into(),
        dir: dir.clone(),
        config: cfg.clone(),
    };
    let backed = backup_existing_core_jar(&dir, &jar, &rec).unwrap();
    assert!(dir.join(".core-backups").join(&backed).exists());

    // Simulate upgraded jar build 120
    fs::write(&jar, b"paper-build-120-bytes").unwrap();
    cfg.core.build = "120".to_string();
    cfg.core.sha256 = compute_file_sha256(&jar).unwrap();
    cfg.save_to_dir(&dir).unwrap();

    // CLI rollback should restore build 100
    let rb = run_cli(&home, &socket, &["core", "rollback", "paper1", "--json"]);
    assert!(
        rb.status.success(),
        "core rollback failed: {}",
        String::from_utf8_lossy(&rb.stderr)
    );
    let rb_json: Value = serde_json::from_slice(&rb.stdout).unwrap();
    assert_eq!(rb_json["build"], "100");
    assert_eq!(fs::read(&jar).unwrap(), b"paper-build-100-bytes");

    // Seed a managed plugin entry & file, then test `mod list` and `mod remove`
    let plugins_dir = dir.join("plugins");
    fs::create_dir_all(&plugins_dir).unwrap();
    let plugin_file = plugins_dir.join("spark-1.10.jar");
    fs::write(&plugin_file, b"spark-jar").unwrap();

    let mut cfg2 = ServerConfig::load_from_dir(&dir).unwrap();
    cfg2.mods.push(ModEntry {
        source: "modrinth".into(),
        project: "spark".into(),
        version_id: "ver123".into(),
        filename: "spark-1.10.jar".into(),
        sha256: compute_file_sha256(&plugin_file).unwrap(),
    });
    cfg2.save_to_dir(&dir).unwrap();

    let list_out = run_cli(&home, &socket, &["mod", "list", "paper1", "--json"]);
    assert!(list_out.status.success());
    let list_json: Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(list_json.as_array().unwrap().len(), 1);
    assert_eq!(list_json[0]["project"], "spark");

    let rm_out = run_cli(
        &home,
        &socket,
        &["mod", "remove", "paper1", "spark", "--json"],
    );
    assert!(rm_out.status.success());
    assert!(
        !plugin_file.exists(),
        "plugin jar should be removed from disk"
    );
    let cfg_after = ServerConfig::load_from_dir(&dir).unwrap();
    assert!(cfg_after.mods.is_empty());
}

#[test]
fn test_ui_and_attach_require_tty_exit_code_2() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let socket = tmp.path().join("daemon.sock");

    let ui = run_cli(&home, &socket, &["ui"]);
    assert_eq!(ui.status.code(), Some(2));

    let attach = run_cli(&home, &socket, &["attach", "any"]);
    assert_eq!(attach.status.code(), Some(2));
}
