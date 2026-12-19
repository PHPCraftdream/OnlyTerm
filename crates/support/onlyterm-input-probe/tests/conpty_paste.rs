//! A pasted text must reach a receiver that reads the console the way Codex
//! 0.178.0 does, through the `conpty.dll` / `OpenConsole.exe` pair that OnlyTerm
//! ships. Real ConPTY, the OnlyTerm terminal model, no GUI and no network.
//!
//! The pair under test is the one in `assets/windows/conhost`, or the folder in
//! `ONLYTERM_PROBE_PAIR_DIR`. Each run copies the stand and the pair into a new
//! folder, so the pair that is loaded is the pair that is named in the report.
#![cfg(windows)]

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const PAIR: [&str; 2] = ["conpty.dll", "OpenConsole.exe"];

fn pair_dir() -> PathBuf {
    std::env::var_os("ONLYTERM_PROBE_PAIR_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../assets/windows/conhost")
        })
}

fn sha256(path: &Path) -> String {
    Sha256::digest(std::fs::read(path).unwrap())
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect()
}

fn drive(mode: &str) -> serde_json::Value {
    let pair = pair_dir();
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("onlyterm-input-probe.exe");
    std::fs::copy(env!("CARGO_BIN_EXE_onlyterm-input-probe"), &exe).unwrap();
    for name in PAIR {
        std::fs::copy(pair.join(name), dir.path().join(name)).unwrap();
    }
    let report = dir.path().join("report.json");
    let mut child = Command::new(&exe)
        .args(["drive", "--mode", mode, "--out"])
        .arg(&report)
        .current_dir(dir.path())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() > deadline {
            // The stand started by this test, nothing else.
            child.kill().ok();
            panic!("the stand did not finish");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();

    // The report names the pair that was really loaded.
    let host = &json["host"];
    assert_eq!(host["conpty_loaded_beside_driver"], true, "{host}");
    assert_eq!(host["open_console_found"], true, "{host}");
    assert_eq!(
        host["conpty_sha256"],
        sha256(&pair.join("conpty.dll")),
        "{host}"
    );
    assert_eq!(
        host["open_console_sha256"],
        sha256(&pair.join("OpenConsole.exe")),
        "{host}"
    );
    json
}

fn assert_all_pass(json: &serde_json::Value) {
    let cases = json["cases"].as_array().unwrap();
    assert!(!cases.is_empty());
    let bad: Vec<String> = cases
        .iter()
        .filter(|case| case["status"] != "pass")
        .map(|case| {
            format!(
                "{}: {} at {} ({})",
                case["case"], case["status"], case["first_divergence"], case["detail"]
            )
        })
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The files in `assets/windows/conhost` are exactly what the manifest records:
/// one pair, one version, no stray replacement of a single file.
#[test]
fn shipped_pair_matches_the_manifest() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../assets/windows/conhost");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(assets.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["schema"], 1);
    let files = manifest["files"].as_object().unwrap();
    assert_eq!(files.len(), PAIR.len());
    let mut versions = std::collections::BTreeSet::new();
    for name in PAIR {
        let entry = &files[name];
        let path = assets.join(name);
        assert_eq!(
            entry["sha256"],
            sha256(&path),
            "{name} differs from the manifest"
        );
        assert_eq!(
            entry["size"],
            std::fs::metadata(&path).unwrap().len(),
            "{name}"
        );
        assert_eq!(entry["architecture"], "x64", "{name}");
        versions.insert(entry["file_version"].as_str().unwrap().to_string());
    }
    assert_eq!(
        versions.len(),
        1,
        "the pair must be of one version: {versions:?}"
    );
}

#[test]
fn framed_input_keeps_the_pasted_text() {
    assert_all_pass(&drive("codex-framed"));
}

#[test]
fn native_input_keeps_the_pasted_text() {
    assert_all_pass(&drive("native"));
}
