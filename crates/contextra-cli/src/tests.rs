use super::*;

fn run(args: &[&str]) -> Result<Command, &'static str> {
    parse(args.iter().map(OsString::from))
}

#[test]
fn parses_mcp_subcommand() {
    assert!(matches!(
        run(&["mcp", "--data-dir", "/d", "--allow-write", "--allow-erase"]),
        Ok(Command::Mcp(McpArgs { data_dir, allow_write: true, allow_erase: true, .. })) if data_dir == Some(PathBuf::from("/d"))
    ));
    assert!(matches!(
        run(&["mcp"]),
        Ok(Command::Mcp(McpArgs {
            allow_write: false,
            allow_erase: false,
            ..
        }))
    ));
    assert_eq!(run(&["mcp", "--data-dir"]), Err(USAGE));
    assert_eq!(run(&["gui"]), Err(USAGE));
    assert_eq!(run(&["mcp", "--unknown"]), Err(USAGE));
}

#[test]
fn parses_ingest_subcommand() {
    assert_eq!(
        run(&[
            "ingest",
            "./fixtures",
            "--data-dir",
            "/d",
            "--collection",
            "docs",
            "--json",
            "--embedder",
            "ollama",
            "--embed-url",
            "http://127.0.0.1:11434",
            "--embed-model",
            "nomic-embed-text",
        ]),
        Ok(Command::Ingest(IngestArgs {
            path: PathBuf::from("./fixtures"),
            data_dir: Some(PathBuf::from("/d")),
            profile: None,
            collection: "docs".to_string(),
            json: true,
            acl_labels: Default::default(),
            embed: EmbedderArgs {
                embedder: Some("ollama".to_string()),
                embed_url: Some("http://127.0.0.1:11434".to_string()),
                embed_model: Some("nomic-embed-text".to_string()),
            },
        }))
    );
    // Flags vor dem Pfad funktionieren ebenfalls.
    assert_eq!(
        run(&["ingest", "--data-dir", "/d", "a.txt"]),
        Ok(Command::Ingest(IngestArgs {
            path: PathBuf::from("a.txt"),
            data_dir: Some(PathBuf::from("/d")),
            profile: None,
            collection: DEFAULT_COLLECTION.to_string(),
            json: false,
            acl_labels: Default::default(),
            embed: EmbedderArgs::default(),
        }))
    );
    // Fehlfälle
    assert_eq!(run(&["ingest"]), Err(USAGE));
    assert_eq!(run(&["ingest", "a", "b"]), Err(USAGE));
    assert_eq!(run(&["ingest", "a", "--data-dir"]), Err(USAGE));
    assert_eq!(run(&["ingest", "a", "--collection"]), Err(USAGE));
    assert_eq!(run(&["ingest", "a", "--embedder"]), Err(USAGE));
    assert_eq!(run(&["ingest", "a", "--unknown"]), Err(USAGE));
}

#[test]
fn parses_search_subcommand() {
    assert_eq!(
        run(&[
            "search",
            "was steht im vertrag",
            "--json",
            "--data-dir",
            "/d",
            "--collection",
            "docs",
            "-k",
            "5",
        ]),
        Ok(Command::Search(SearchArgs {
            query: "was steht im vertrag".to_string(),
            data_dir: Some(PathBuf::from("/d")),
            profile: None,
            collection: "docs".to_string(),
            k: 5,
            json: true,
            acl_labels: Default::default(),
            embed: EmbedderArgs::default(),
        }))
    );
    assert_eq!(
        run(&["search", "frage"]),
        Ok(Command::Search(SearchArgs {
            query: "frage".to_string(),
            data_dir: None,
            profile: None,
            collection: DEFAULT_COLLECTION.to_string(),
            k: DEFAULT_SEARCH_K,
            json: false,
            acl_labels: Default::default(),
            embed: EmbedderArgs::default(),
        }))
    );
    // Fehlfälle
    assert_eq!(run(&["search"]), Err(USAGE));
    assert_eq!(run(&["search", "a", "b"]), Err(USAGE));
    assert_eq!(run(&["search", "a", "-k"]), Err(USAGE));
    assert_eq!(run(&["search", "a", "-k", "0"]), Err(USAGE));
    assert_eq!(run(&["search", "a", "-k", "abc"]), Err(USAGE));
    assert_eq!(run(&["search", "a", "--unknown"]), Err(USAGE));
}

#[test]
fn parses_delete_subcommand() {
    assert_eq!(
        run(&[
            "delete",
            "docs/a.md",
            "--data-dir",
            "/d",
            "--collection",
            "notes",
            "--report",
            "/tmp/r.json",
            "--json",
        ]),
        Ok(Command::Delete(DeleteArgs {
            source: "docs/a.md".to_string(),
            data_dir: Some(PathBuf::from("/d")),
            profile: None,
            collection: "notes".to_string(),
            derived: DerivedPolicy::Reject,
            confirm_keep_derived: false,
            report: Some(PathBuf::from("/tmp/r.json")),
            json: true,
        }))
    );
    assert_eq!(
        run(&["delete", "a.md"]),
        Ok(Command::Delete(DeleteArgs {
            source: "a.md".to_string(),
            data_dir: None,
            profile: None,
            collection: DEFAULT_COLLECTION.to_string(),
            derived: DerivedPolicy::Reject,
            confirm_keep_derived: false,
            report: None,
            json: false,
        }))
    );
    // Fehlfälle
    assert_eq!(run(&["delete"]), Err(USAGE));
    assert_eq!(run(&["delete", "a", "b"]), Err(USAGE));
    assert_eq!(run(&["delete", "a", "--data-dir"]), Err(USAGE));
    assert_eq!(run(&["delete", "a", "--collection"]), Err(USAGE));
    assert_eq!(run(&["delete", "a", "--report"]), Err(USAGE));
    assert_eq!(run(&["delete", "a", "--unknown"]), Err(USAGE));
}

#[test]
fn parses_doctor_wal_and_reembed() {
    assert!(matches!(
        run(&["doctor", "--json", "--data-dir", "/d", "--embedder", "none"]),
        Ok(Command::Doctor(DoctorArgs { json: true, data_dir, embed, .. }))
            if data_dir == Some(PathBuf::from("/d")) && embed.embedder.as_deref() == Some("none")
    ));
    assert!(matches!(
        run(&["wal", "inspect", "--json"]),
        Ok(Command::WalInspect(WalInspectArgs {
            json: true,
            data_dir: None
        }))
    ));
    assert!(matches!(
        run(&["wal", "repair"]),
        Ok(Command::WalRepair(WalRepairArgs { confirm: false, .. }))
    ));
    assert!(matches!(
        run(&["wal", "repair", "--confirm"]),
        Ok(Command::WalRepair(WalRepairArgs { confirm: true, .. }))
    ));
    assert!(matches!(
        run(&["reembed", "--collection", "c"]),
        Ok(Command::Reembed(ReembedArgs { collection, .. })) if collection == "c"
    ));
    assert_eq!(run(&["wal"]), Err(USAGE));
    assert_eq!(run(&["wal", "x"]), Err(USAGE));
    assert_eq!(run(&["wal", "inspect", "--confirm"]), Err(USAGE));
    assert_eq!(run(&["wal", "repair", "--json"]), Err(USAGE));
    assert_eq!(run(&["doctor", "extra"]), Err(USAGE));
    assert_eq!(run(&["reembed", "--collection"]), Err(USAGE));
}

#[test]
fn parses_erase_subcommand() {
    assert!(matches!(
        run(&["erase", "a", "b", "--stage", "retired"]),
        Ok(Command::Erase(EraseArgs { sources, stage: EraseStageArg::Retired, .. }))
            if sources == ["a", "b"]
    ));
    assert!(matches!(
        run(&["erase", "a"]),
        Ok(Command::Erase(EraseArgs {
            stage: EraseStageArg::Purged,
            ..
        }))
    ));
    assert_eq!(run(&["erase"]), Err(USAGE));
    assert!(matches!(
        run(&["erase", "a", "--cascade", "--reason", "legal_request"]),
        Ok(Command::Erase(EraseArgs {
            derived: DerivedPolicy::Cascade,
            reason: ErasureReason::LegalRequest,
            ..
        }))
    ));
    assert!(matches!(
        run(&["erase", "--resume"]),
        Ok(Command::Erase(EraseArgs { resume: true, .. }))
    ));
    assert_eq!(run(&["erase", "a", "--resume"]), Err(USAGE));
    for ignored in [
        &["--report", "r.json"][..],
        &["--stage", "retired"],
        &["--reason", "legal_request"],
        &["--collection", "c"],
        &["--cascade"],
        &["--keep-derived"],
        &["--confirm-keep-derived"],
    ] {
        let args = [&["erase", "--resume"][..], ignored].concat();
        assert_eq!(run(&args), Err(USAGE), "{args:?}");
    }
    assert_eq!(
        run(&["erase", "a", "--cascade", "--keep-derived"]),
        Err(USAGE)
    );
    assert_eq!(run(&["erase", "a", "--reason", "weil"]), Err(USAGE));
    assert_eq!(run(&["erase", "a", "--stage", "gated"]), Err(USAGE));
    assert!(matches!(
        run(&["erase", "a", "--stage", "crypto-erased"]),
        Ok(Command::Erase(EraseArgs {
            stage: EraseStageArg::CryptoErased,
            ..
        }))
    ));
    assert!(matches!(
        run(&["erase", "a", "--stage", "crypto_erased"]),
        Ok(Command::Erase(EraseArgs {
            stage: EraseStageArg::CryptoErased,
            ..
        }))
    ));
    assert!(matches!(
        run(&["erase", "a", "--keep-derived", "--confirm-keep-derived"]),
        Ok(Command::Erase(EraseArgs {
            derived: DerivedPolicy::Keep,
            confirm_keep_derived: true,
            ..
        }))
    ));
}

#[test]
fn parses_drop_collection_and_erase_tenant() {
    assert_eq!(
        run(&[
            "drop-collection",
            "projekte",
            "--reason",
            "legal_request",
            "--keep-derived",
            "--confirm-keep-derived",
            "--data-dir",
            "/d",
            "--json",
        ]),
        Ok(Command::DropCollection(DropCollectionArgs {
            collection: "projekte".to_string(),
            reason: ErasureReason::LegalRequest,
            derived: DerivedPolicy::Keep,
            confirm_keep_derived: true,
            data_dir: Some(PathBuf::from("/d")),
            profile: None,
            json: true,
        }))
    );
    assert_eq!(run(&["drop-collection"]), Err(USAGE));
    assert_eq!(run(&["drop-collection", "a", "b"]), Err(USAGE));
    assert_eq!(
        run(&["drop-collection", "a", "--cascade", "--keep-derived"]),
        Err(USAGE)
    );

    assert_eq!(
        run(&[
            "erase-tenant",
            "--reason",
            "tenant_offboarding",
            "--cascade",
            "--data-dir",
            "/d",
            "--json",
        ]),
        Ok(Command::EraseTenant(EraseTenantArgs {
            reason: ErasureReason::TenantOffboarding,
            derived: DerivedPolicy::Cascade,
            confirm_keep_derived: false,
            data_dir: Some(PathBuf::from("/d")),
            profile: None,
            json: true,
        }))
    );
    assert_eq!(run(&["erase-tenant", "extra"]), Err(USAGE));
    assert_eq!(
        run(&["erase-tenant", "--cascade", "--keep-derived"]),
        Err(USAGE)
    );
}

#[test]
fn parses_hold_subcommand() {
    assert_eq!(
        run(&[
            "hold",
            "set",
            "docs/a.md",
            "--hold-id",
            "h-1",
            "--reason",
            "rechtsstreit",
            "--collection",
            "akten",
            "--data-dir",
            "/d",
            "--json",
        ]),
        Ok(Command::Hold(HoldArgs {
            action: HoldAction::Set {
                hold_id: "h-1".to_string(),
                reason: "rechtsstreit".to_string(),
            },
            source: "docs/a.md".to_string(),
            data_dir: Some(PathBuf::from("/d")),
            profile: None,
            collection: "akten".to_string(),
            json: true,
        }))
    );
    assert_eq!(
        run(&["hold", "release", "docs/a.md", "--hold-id", "h-1"]),
        Ok(Command::Hold(HoldArgs {
            action: HoldAction::Release {
                hold_id: "h-1".to_string(),
            },
            source: "docs/a.md".to_string(),
            data_dir: None,
            profile: None,
            collection: DEFAULT_COLLECTION.to_string(),
            json: false,
        }))
    );
    assert_eq!(
        run(&["hold", "state", "docs/a.md", "--json"]),
        Ok(Command::Hold(HoldArgs {
            action: HoldAction::State,
            source: "docs/a.md".to_string(),
            data_dir: None,
            profile: None,
            collection: DEFAULT_COLLECTION.to_string(),
            json: true,
        }))
    );
    // Fehlfälle
    assert_eq!(run(&["hold"]), Err(USAGE));
    assert_eq!(run(&["hold", "unknown", "a"]), Err(USAGE));
    assert_eq!(run(&["hold", "set", "a", "--hold-id", "h-1"]), Err(USAGE));
    assert_eq!(run(&["hold", "set", "a", "--reason", "r"]), Err(USAGE));
    assert_eq!(
        run(&["hold", "set", "--hold-id", "h-1", "--reason", "r"]),
        Err(USAGE)
    );
    assert_eq!(
        run(&["hold", "set", "a", "b", "--hold-id", "h-1", "--reason", "r"]),
        Err(USAGE)
    );
    assert_eq!(run(&["hold", "release", "a"]), Err(USAGE));
    assert_eq!(
        run(&["hold", "release", "a", "--hold-id", "h-1", "--reason", "r"]),
        Err(USAGE)
    );
    assert_eq!(run(&["hold", "state", "a", "--hold-id", "h-1"]), Err(USAGE));
    assert_eq!(run(&["hold", "state", "a", "--reason", "r"]), Err(USAGE));
    assert_eq!(run(&["hold", "state"]), Err(USAGE));
}

#[test]
fn parses_verify_erased_subcommand() {
    assert_eq!(
        run(&["verify-erased", "canary-uuid", "--data-dir", "/d", "--json",]),
        Ok(Command::VerifyErased(VerifyErasedArgs {
            target: VerifyTarget::Source("canary-uuid".to_string()),
            collection: None,
            data_dir: Some(PathBuf::from("/d")),
            profile: None,
            json: true,
        }))
    );
    assert_eq!(run(&["verify-erased"]), Err(USAGE));
    assert_eq!(run(&["verify-erased", "a", "b"]), Err(USAGE));
    assert_eq!(run(&["verify-erased", "a", "--data-dir"]), Err(USAGE));
    assert!(matches!(
        run(&["verify-erased", "--bytes", "x"]),
        Ok(Command::VerifyErased(VerifyErasedArgs { target: VerifyTarget::Bytes(b), .. })) if b == "x"
    ));
    assert_eq!(run(&["verify-erased", "a", "--bytes", "x"]), Err(USAGE));
    assert_eq!(
        run(&["verify-erased", "--bytes", "x", "--collection", "c"]),
        Err(USAGE)
    );
}

#[test]
fn parses_purge_and_key_file() {
    assert_eq!(
        run(&["purge", "--data-dir", "/d", "--json"]),
        Ok(Command::Purge(PurgeArgs {
            data_dir: Some(PathBuf::from("/d")),
            profile: None,
            json: true,
        }))
    );
    assert_eq!(run(&["purge", "quelle"]), Err(USAGE));

    let take = |args: &[&str]| take_key_file(args.iter().map(OsString::from));
    assert_eq!(
        take(&["search", "--key-file", "/k", "frage"]),
        Ok((
            vec!["search".into(), "frage".into()],
            Some(OsString::from("/k"))
        ))
    );
    assert_eq!(
        take(&["verify-erased", "--bytes", "--key-file"]),
        Ok((
            vec![
                "verify-erased".into(),
                "--bytes".into(),
                "--key-file".into()
            ],
            None
        ))
    );
    assert_eq!(take(&["purge", "--key-file"]), Err(USAGE));
    assert_eq!(
        take(&["purge", "--key-file", "a", "--key-file", "b"]),
        Err(USAGE)
    );
}

#[test]
fn help_and_version_are_commands_not_errors() {
    assert_eq!(run(&["--help"]), Ok(Command::Help));
    assert_eq!(run(&["-h"]), Ok(Command::Help));
    assert_eq!(run(&[]), Ok(Command::Help));
    assert_eq!(run(&["--version"]), Ok(Command::Version));
    assert_eq!(run(&["-V"]), Ok(Command::Version));
}

#[test]
fn parses_global_profile_flag_before_and_after_subcommand() {
    assert!(matches!(
        run(&["--profile", "regulated", "doctor", "--json"]),
        Ok(Command::Doctor(DoctorArgs { profile: Some(p), json: true, .. })) if p == "regulated"
    ));
    assert!(matches!(
        run(&["doctor", "--profile", "edge", "--json"]),
        Ok(Command::Doctor(DoctorArgs { profile: Some(p), json: true, .. })) if p == "edge"
    ));
    assert!(matches!(
        run(&["mcp", "--profile", "regulated", "--allow-write"]),
        Ok(Command::Mcp(McpArgs { profile: Some(p), allow_write: true, .. })) if p == "regulated"
    ));
    assert!(matches!(
        run(&["verify-erased", "--bytes", "--profile"]),
        Ok(Command::VerifyErased(VerifyErasedArgs {
            target: VerifyTarget::Bytes(b),
            profile: None,
            ..
        })) if b == "--profile"
    ));
    assert_eq!(run(&["doctor", "--profile"]), Err(USAGE));
    assert_eq!(
        run(&["--profile", "standard", "doctor", "--profile", "regulated"]),
        Err(USAGE)
    );
}
