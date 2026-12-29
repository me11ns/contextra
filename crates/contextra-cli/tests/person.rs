//! `contextra person` (`B-766`): Suche, Auskunft, Löschauftrag am Binary; Suchbegriffe
//! erscheinen in keinem Protokoll.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::path::Path;
use std::process::{Command, Output};

fn run(data: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_contextra"))
        .args(args)
        .arg("--data-dir")
        .arg(data)
        .env("CONTEXTRA_LOG", "trace")
        .env_remove("CONTEXTRA_KEY_FILE")
        .env_remove("CONTEXTRA_PASSPHRASE")
        .output()
        .unwrap()
}

#[test]
fn suche_auskunft_und_loeschung_ohne_suchnamen_im_protokoll() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let docs = dir.path().join("docs");
    std::fs::create_dir(&docs).unwrap();
    std::fs::write(docs.join("brief.txt"), "Vertrag mit Juergen Zebrowski.").unwrap();
    std::fs::write(docs.join("frei.txt"), "Ohne Bezug.").unwrap();
    let ingest = run(
        &data,
        &["ingest", docs.to_str().unwrap(), "--embedder", "none"],
    );
    assert!(ingest.status.success(), "{ingest:?}");

    let search = run(
        &data,
        &["person", "search", "--name", "Jürgen Zebrowski", "--json"],
    );
    assert!(search.status.success(), "{search:?}");
    let report: serde_json::Value = serde_json::from_slice(&search.stdout).unwrap();
    assert_eq!(report["complete"], false);
    assert_eq!(report["hits"].as_array().unwrap().len(), 1);
    assert!(!report["not_searched"].as_array().unwrap().is_empty());
    let source = report["hits"][0]["source"].as_str().unwrap().to_string();
    assert!(source.ends_with("brief.txt"), "{source}");
    let log = String::from_utf8_lossy(&search.stderr).to_lowercase();
    assert!(!log.contains("zebrowski"), "{log}");

    let text = run(&data, &["person", "search", "--name", "Jürgen Zebrowski"]);
    assert!(String::from_utf8_lossy(&text.stdout).contains("Keine Vollständigkeitszusage"));

    let inside = data.join("auskunft.json");
    let refused = run(
        &data,
        &[
            "person",
            "export",
            &source,
            "--out",
            inside.to_str().unwrap(),
        ],
    );
    assert_eq!(refused.status.code(), Some(2), "{refused:?}");

    let file = dir.path().join("auskunft.json");
    let export = run(
        &data,
        &["person", "export", &source, "--out", file.to_str().unwrap()],
    );
    assert!(export.status.success(), "{export:?}");
    let content = std::fs::read_to_string(&file).unwrap();
    assert!(content.contains("Juergen Zebrowski"), "{content}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let partial = run(
        &data,
        &[
            "person",
            "export",
            &source,
            "gibt-es-nicht",
            "--out",
            file.to_str().unwrap(),
        ],
    );
    assert_eq!(partial.status.code(), Some(6), "{partial:?}");

    let erase = run(&data, &["erase", &source]);
    assert!(erase.status.success(), "{erase:?}");
    let after = run(
        &data,
        &["person", "search", "--name", "Jürgen Zebrowski", "--json"],
    );
    let report: serde_json::Value = serde_json::from_slice(&after.stdout).unwrap();
    assert_eq!(report["hits"].as_array().unwrap().len(), 0, "{report}");
}
