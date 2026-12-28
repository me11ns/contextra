//! AP4 (`D-231`): End-to-End-CLI-Test für `contextra hold set|state|release` und `erase`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;

use serde_json::Value;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_contextra")
}

#[test]
fn hold_set_blocks_erase_and_release_allows_purge() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();

    let file_path = docs.path().join("akte.txt");
    std::fs::write(&file_path, "Vertrauliche Akte fuer Legal Hold Test.").unwrap();

    let data_dir = data.path().to_str().unwrap();
    let source = file_path.to_str().unwrap();

    // 1. Ingest
    let ingest = Command::new(bin())
        .args([
            "ingest",
            docs.path().to_str().unwrap(),
            "--data-dir",
            data_dir,
            "--embedder",
            "none",
        ])
        .output()
        .unwrap();
    assert!(
        ingest.status.success(),
        "ingest failed: {}",
        String::from_utf8_lossy(&ingest.stderr)
    );

    // 2. hold set
    let set = Command::new(bin())
        .args([
            "hold",
            "set",
            source,
            "--hold-id",
            "case-42",
            "--reason",
            "Beweissicherung",
            "--data-dir",
            data_dir,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "hold set failed: {}",
        String::from_utf8_lossy(&set.stderr)
    );
    let set_json: Value = serde_json::from_slice(&set.stdout).unwrap();
    assert_eq!(set_json.get("action"), Some(&serde_json::json!("set")));
    assert_eq!(set_json.get("hold_id"), Some(&serde_json::json!("case-42")));
    assert_eq!(
        set_json.get("reason"),
        Some(&serde_json::json!("Beweissicherung"))
    );
    assert_eq!(set_json.get("ok"), Some(&serde_json::json!(true)));

    // 3. erase unter aktivem Hold -> Exit 10 (Restricted)
    let blocked = Command::new(bin())
        .args(["erase", source, "--data-dir", data_dir, "--json"])
        .output()
        .unwrap();
    assert_eq!(
        blocked.status.code(),
        Some(10),
        "erwartete Exit 10 bei Legal Hold, erhielt {:?} / stdout={} / stderr={}",
        blocked.status.code(),
        String::from_utf8_lossy(&blocked.stdout),
        String::from_utf8_lossy(&blocked.stderr)
    );
    let blocked_json: Value = serde_json::from_slice(&blocked.stdout).unwrap();
    assert_eq!(
        blocked_json.get("stage"),
        Some(&serde_json::json!("restricted"))
    );

    // 4. hold state zeigt aktiven Hold und restricted=true
    let state = Command::new(bin())
        .args(["hold", "state", source, "--data-dir", data_dir, "--json"])
        .output()
        .unwrap();
    assert!(
        state.status.success(),
        "hold state failed: {}",
        String::from_utf8_lossy(&state.stderr)
    );
    let state_json: Value = serde_json::from_slice(&state.stdout).unwrap();
    assert_eq!(state_json.get("action"), Some(&serde_json::json!("state")));
    assert_eq!(state_json.get("restricted"), Some(&serde_json::json!(true)));
    assert_eq!(
        state_json.get("holds"),
        Some(&serde_json::json!(["case-42"]))
    );

    // 5. hold release hebt Hold auf
    let release = Command::new(bin())
        .args([
            "hold",
            "release",
            source,
            "--hold-id",
            "case-42",
            "--data-dir",
            data_dir,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        release.status.success(),
        "hold release failed: {}",
        String::from_utf8_lossy(&release.stderr)
    );
    let release_json: Value = serde_json::from_slice(&release.stdout).unwrap();
    assert_eq!(
        release_json.get("action"),
        Some(&serde_json::json!("release"))
    );
    assert_eq!(release_json.get("holds"), Some(&serde_json::json!([])));

    // 6. erase nach hold release -> Exit 0 (Purged)
    let erased = Command::new(bin())
        .args(["erase", source, "--data-dir", data_dir, "--json"])
        .output()
        .unwrap();
    assert_eq!(
        erased.status.code(),
        Some(0),
        "erwartete Exit 0 nach hold release, erhielt {:?} / stdout={} / stderr={}",
        erased.status.code(),
        String::from_utf8_lossy(&erased.stdout),
        String::from_utf8_lossy(&erased.stderr)
    );
    let erased_json: Value = serde_json::from_slice(&erased.stdout).unwrap();
    assert_eq!(erased_json.get("stage"), Some(&serde_json::json!("purged")));
}
