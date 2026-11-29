use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sixng_cli_{label}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn cli_without_game(cfg_dir: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sixng"));
    cmd.env_remove("SIXNG_GAME")
        .env("APPDATA", cfg_dir)
        .env("HOME", cfg_dir)
        .env("XDG_CONFIG_HOME", cfg_dir);
    cmd
}

#[test]
fn raw_decode_works_without_game_directory() {
    let dir = temp_dir("raw_decode_ok");
    let cfg = dir.join("cfg");
    let work = dir.join("work");
    std::fs::create_dir_all(&cfg).unwrap();
    let input = dir.join("pixel.rgba");
    let output = dir.join("pixel.png");
    std::fs::write(&input, [0x12u8, 0x34, 0x56, 0xFF]).unwrap();

    let res = cli_without_game(&cfg)
        .arg("--work")
        .arg(&work)
        .args(["raw-decode"])
        .arg(&input)
        .args(["28", "1", "1"])
        .arg(&output)
        .output()
        .expect("spawn sixng");

    assert!(
        res.status.success(),
        "expected raw-decode to succeed without --game; stdout={}, stderr={}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr),
    );
    let json: serde_json::Value =
        serde_json::from_slice(&res.stdout).expect("valid json stdout");
    assert_eq!(json["ok"], serde_json::Value::Bool(true));

    let png = std::fs::read(&output).expect("output png written");
    assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn raw_decode_missing_input_fails_with_io_error_not_game_root() {
    let dir = temp_dir("raw_decode_missing");
    let cfg = dir.join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let missing = dir.join("does_not_exist.rgba");
    let output = dir.join("out.png");

    let res = cli_without_game(&cfg)
        .args(["raw-decode"])
        .arg(&missing)
        .args(["28", "1", "1"])
        .arg(&output)
        .output()
        .expect("spawn sixng");

    assert!(!res.status.success());
    let stdout = String::from_utf8_lossy(&res.stdout);
    assert!(
        !stdout.contains("no game folder set"),
        "raw-decode should report missing input, not missing game folder: {stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn game_dependent_commands_still_require_game_directory() {
    let dir = temp_dir("info_needs_game");
    let cfg = dir.join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();

    let res = cli_without_game(&cfg)
        .arg("info")
        .output()
        .expect("spawn sixng");

    assert!(!res.status.success());
    let stdout = String::from_utf8_lossy(&res.stdout);
    assert!(
        stdout.contains("no game folder set"),
        "expected game-dependent command to require game folder, got: {stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
