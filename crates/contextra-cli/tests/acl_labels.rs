//! `B-876` (`D-232`): `ingest` und `search` mit ACL-Labels gegen das Binary.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_contextra"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn labels_beschraenken_ingest_und_search() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    std::fs::write(docs.path().join("a.txt"), "Gehaltsliste Quartal").unwrap();
    let (d, s) = (data.path().to_str().unwrap(), docs.path().to_str().unwrap());
    let base = ["--data-dir", d, "--embedder", "none"];
    let ok = |args: &[&str]| {
        let out = run(&[args, &base[..]].concat());
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let found = |labels: &[&str]| {
        ok(&[&["search", "Gehaltsliste", "--json"], labels].concat()).contains("a.txt")
    };

    ok(&["ingest", s, "--acl-labels", "geheim, team"]);
    assert!(!found(&[]));
    assert!(!found(&["--acl-labels", "fremd"]));
    assert!(found(&["--acl-labels", "fremd,team"]));

    // Ohne Angabe gibt `ingest` nichts frei.
    ok(&["ingest", s]);
    assert!(!found(&[]));
}

/// Eine leere Liste (etwa aus einer leeren Shell-Variablen) gibt nichts stillschweigend frei.
#[test]
fn leere_oder_fehlende_labels_sind_ein_bedienfehler() {
    let data = tempfile::tempdir().unwrap();
    let d = data.path().to_str().unwrap();
    for args in [
        &["ingest", d, "--acl-labels", ""][..],
        &["ingest", d, "--acl-labels", " , "][..],
        &["ingest", d, "--acl-labels", "--json"][..],
        &["search", "x", "--acl-labels"][..],
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
}
