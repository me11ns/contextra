//! Abnahme von `L-4` (Löschfrist) und `L-8` (Legal Hold, Collection- und Mandantenlöschung)
//! gegen das Release-Binary (`B-1007`, `B-1008`, `L-9`).
//!
//! Jede Abwesenheit hat eine Positivkontrolle. Verschlüsselt sagt eine Bytesuche nichts über den
//! Chiffretext; dort zählen Beleg, Exit-Code und Suche (`D-226`).

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Output;

use contextra_e2e::forensik::{assert_absent, assert_present};
use contextra_e2e::{cli_command, containing, ensure, hits, Mcp, Res};
use serde_json::{json, Value};

const EXIT_POLICY: i32 = 10;
const SECRET: &str = "ein-geheimnis-mit-mindestens-32-bytes-laenge-store-a";

const DELETION_LIST: &str = "CONTEXTRA_DELETION_LIST";

/// Datenverzeichnis, Dokumentordner und optional die Schlüsseldatei eines Laufs.
struct Store {
    data: tempfile::TempDir,
    docs: tempfile::TempDir,
    root: PathBuf,
    key: Option<PathBuf>,
    _key_dir: tempfile::TempDir,
    list_dir: tempfile::TempDir,
}

fn tmp() -> Res<tempfile::TempDir> {
    tempfile::tempdir().map_err(|e| e.to_string())
}

fn io<T>(what: &Path, result: std::io::Result<T>) -> Res<T> {
    result.map_err(|e| format!("{}: {e}", what.display()))
}

fn utf8(path: &Path) -> Res<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("Pfad ist kein UTF-8: {}", path.display()))
}

impl Store {
    fn new(encrypted: bool) -> Res<Self> {
        let data = tmp()?;
        let docs = tmp()?;
        let root = io(docs.path(), std::fs::canonicalize(docs.path()))?;
        let key_dir = tmp()?;
        let key = if encrypted {
            let path = key_dir.path().join("key");
            io(&path, std::fs::write(&path, SECRET))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::Permissions::from_mode(0o600);
                io(&path, std::fs::set_permissions(&path, mode))?;
            }
            Some(path)
        } else {
            None
        };
        Ok(Self {
            data,
            docs,
            root,
            key,
            _key_dir: key_dir,
            list_dir: tmp()?,
        })
    }

    /// `regulated` verlangt eine Löschliste außerhalb des Datenverzeichnisses (`B-782`), und zwar
    /// seit Anlage des Bestands: Deshalb führt jeder Aufruf sie mit.
    fn deletion_list(&self) -> PathBuf {
        self.list_dir.path().join("loeschliste")
    }

    fn encrypted(&self) -> bool {
        self.key.is_some()
    }

    fn phase(&self, what: &str) -> String {
        format!("{what} (verschlüsselt: {})", self.encrypted())
    }

    fn file(&self, name: &str, text: &str) -> Res<String> {
        let path = self.root.join(name);
        io(&path, std::fs::write(&path, format!("{text}\n")))?;
        utf8(&path)
    }

    fn run_env(&self, env: &[(&str, String)], args: &[&str]) -> Res<Output> {
        let mut all: Vec<OsString> = args.iter().map(Into::into).collect();
        if let Some(key) = &self.key {
            all.push("--key-file".into());
            all.push(key.into());
        }
        let mut cmd = cli_command(self.data.path(), &all)?;
        cmd.envs(env.iter().map(|(k, v)| (*k, v.as_str())));
        cmd.env(DELETION_LIST, self.deletion_list());
        cmd.output().map_err(|e| format!("{args:?}: {e}"))
    }

    fn run(&self, args: &[&str]) -> Res<Output> {
        self.run_env(&[], args)
    }

    /// Exit-Code `code`, sonst Fehler mit beiden Ausgaben; liefert stdout.
    fn exit(&self, code: i32, args: &[&str]) -> Res<String> {
        expect(&self.run(args)?, code, &self.phase(&format!("{args:?}")))
    }

    fn json(&self, code: i32, args: &[&str]) -> Res<Value> {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.exit(code, &all)?;
        serde_json::from_str(&out).map_err(|e| format!("{args:?}: kein JSON ({e}): {out}"))
    }

    fn ingest(&self) -> Res {
        self.exit(0, &["ingest", &utf8(&self.root)?]).map(drop)
    }

    fn finds(&self, needle: &str) -> Res<bool> {
        let value = self.json(0, &["search", needle])?;
        Ok(!containing(&hits(&value)?, needle).is_empty())
    }

    /// Positivkontrolle der Bytesuche; verschlüsselt: kein Klartext.
    fn on_disk(&self, canaries: &[&str], what: &str) -> Res {
        if self.encrypted() {
            assert_absent(self.data.path(), canaries, &[], &self.phase(what))
        } else {
            assert_present(self.data.path(), canaries, &[], &self.phase(what))
        }
    }

    fn gone(&self, canaries: &[&str], what: &str) -> Res {
        assert_absent(self.data.path(), canaries, &[], &self.phase(what))
    }

    fn mcp(&self, env: &[(&str, &str)], flags: &[&str]) -> Res<Mcp> {
        let key = self.key.as_deref().map(utf8).transpose()?;
        let mut all = flags.to_vec();
        if let Some(key) = &key {
            all.extend(["--key-file", key]);
        }
        let list = utf8(&self.deletion_list())?;
        let mut env = env.to_vec();
        env.push((DELETION_LIST, &list));
        Mcp::start_with(self.data.path(), &env, &all)
    }
}

fn expect(out: &Output, code: i32, context: &str) -> Res<String> {
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    ensure(
        out.status.code() == Some(code),
        format!(
            "{context}: erwartet Exit {code}, erhalten {:?}\nstdout: {}\nstderr: {}",
            out.status.code(),
            stdout.trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    )?;
    Ok(stdout)
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn flag(value: &Value, key: &str) -> Option<bool> {
    value.get(key).and_then(Value::as_bool)
}

fn stage_is(value: &Value, stage: &str) -> bool {
    field(value, "stage").is_some_and(|s| s.eq_ignore_ascii_case(stage))
}

/// Der Aufruf scheitert wegen des Holds, nicht aus irgendeinem anderen Grund.
fn held(result: Res<Value>, what: &str) -> Res {
    match result {
        Err(e) if e.contains("Legal Hold") => Ok(()),
        other => Err(format!(
            "{what}: nicht wegen Legal Hold abgelehnt: {other:?}"
        )),
    }
}

// --- L-8: Legal Hold --------------------------------------------------------------------

const HELD: &str = "kqzt08holdvwx";
const OTHER: &str = "bleibtbestehent08";

/// Zwei Dokumente, auf dem ersten ein Hold; liefert dessen Quelle.
fn held_store(encrypted: bool) -> Res<(Store, String)> {
    let store = Store::new(encrypted)?;
    let source = store.file("akte.md", &format!("Akte {HELD}."))?;
    store.file("bleibt.md", &format!("Vermerk {OTHER}."))?;
    store.ingest()?;
    store.on_disk(&[HELD], "T-08 vor hold")?;
    store.exit(
        0,
        &[
            "hold",
            "set",
            &source,
            "--hold-id",
            "h1",
            "--reason",
            "Prüfung",
        ],
    )?;
    Ok((store, source))
}

fn assert_still_held(store: &Store, source: &str, after: &str) -> Res {
    ensure(
        store.finds(HELD)?,
        store.phase(&format!("T-08 nach {after}: gehaltenes Dokument fort")),
    )?;
    let state = store.json(0, &["hold", "state", source])?;
    ensure(
        state.get("holds") == Some(&json!(["h1"])),
        format!("T-08 nach {after}: Hold fehlt: {state}"),
    )?;
    store.on_disk(&[HELD], &format!("T-08 nach {after}"))
}

/// Jeder CLI-Weg, der das gehaltene Dokument entfernen oder überschreiben würde, endet mit
/// Exit 10 und lässt es unverändert.
#[test]
fn t08_cli_kein_loeschweg_umgeht_den_hold() -> Res {
    for encrypted in [false, true] {
        let (store, source) = held_store(encrypted)?;
        for args in [
            vec!["delete", source.as_str()],
            vec!["erase", source.as_str(), "--stage", "retired"],
            vec!["erase-tenant"],
        ] {
            store.exit(EXIT_POLICY, &args)?;
            assert_still_held(&store, &source, &args.join(" "))?;
        }
        ensure(
            store.finds(OTHER)?,
            store.phase("T-08: abgelehntes erase-tenant hat ein anderes Dokument entfernt"),
        )?;

        store.file("akte.md", "Akte mit neuer Fassung.")?;
        store.exit(EXIT_POLICY, &["ingest", &utf8(&store.root)?])?;
        assert_still_held(&store, &source, "ingest mit neuer Fassung")?;

        let path = store.docs.path().join("akte.md");
        io(&path, std::fs::remove_file(&path))?;
        store.exit(EXIT_POLICY, &["ingest", &utf8(&store.root)?])?;
        assert_still_held(&store, &source, "ingest ohne die Datei")?;
    }
    Ok(())
}

/// `erase` unter Hold ergibt `restricted`, nie `purged`; der Auftrag bleibt sichtbar offen (`L-2`)
/// und wird nach dem Aufheben ohne Rest ausgeführt.
#[test]
fn t08_erase_unter_hold_ist_restricted_und_wird_nachgeholt() -> Res {
    for encrypted in [false, true] {
        let (store, source) = held_store(encrypted)?;
        let erased = store.json(EXIT_POLICY, &["erase", &source])?;
        ensure(
            stage_is(&erased, "restricted"),
            format!("T-08 erase unter Hold: {erased}"),
        )?;
        ensure(
            !store.finds(HELD)?,
            store.phase("T-08: gesperrtes Dokument noch suchbar"),
        )?;
        store.on_disk(&[HELD], "T-08 nach erase unter Hold")?;
        let verify = store.json(EXIT_POLICY, &["verify-erased", &source])?;
        ensure(
            field(&verify, "evidence") == Some("restricted"),
            format!("T-08 verify-erased unter Hold: {verify}"),
        )?;
        // 7: offener Auftrag, weder Erfolg noch vergessen.
        store.exit(7, &["erase", "--resume"])?;
        store.exit(7, &["doctor"])?;

        store.exit(0, &["hold", "release", &source, "--hold-id", "h1"])?;
        let verify = store.json(0, &["verify-erased", &source])?;
        let basis = if encrypted { "seal" } else { "content_scan" };
        ensure(
            field(&verify, "evidence") == Some("purged") && field(&verify, "basis") == Some(basis),
            format!("T-08 nach release: {verify}"),
        )?;
        store.gone(&[HELD], "T-08 nach release")?;
        ensure(
            store.finds(OTHER)?,
            store.phase("T-08: release hat ein anderes Dokument entfernt"),
        )?;
    }
    Ok(())
}

/// `purge` darf keinen Erfolg melden, solange eine verlangte Löschung unter Hold zurücksteht
/// (`L-8`: nie `Purged`; CLI-Vertrag: Exit 10 bei Sperre).
#[test]
fn t08_purge_meldet_bei_zurueckgestellter_loeschung_nie_purged() -> Res {
    for encrypted in [false, true] {
        let (store, source) = held_store(encrypted)?;
        store.exit(EXIT_POLICY, &["erase", &source])?;
        store.on_disk(&[HELD], "T-08 vor purge")?;
        let report = store.json(EXIT_POLICY, &["purge"])?;
        ensure(
            !stage_is(&report, "purged"),
            format!("T-08 purge unter Hold meldet purged: {report}"),
        )?;
        store.on_disk(&[HELD], "T-08 nach purge")?;
    }
    Ok(())
}

#[test]
fn t08_mcp_und_collection_wege_achten_den_hold() -> Res {
    for encrypted in [false, true] {
        let store = Store::new(encrypted)?;
        let doc = json!({"id": "a", "collection": "akte", "confirm": true});
        let drop_args = json!({"collection": "akte", "confirm": true});
        {
            let mut mcp = store.mcp(&[], &["--allow-erase"])?;
            mcp.call("contextra_create_collection", json!({"name": "akte"}))?;
            mcp.call(
                "contextra_insert",
                json!({"id": "a", "collection": "akte", "text": format!("Akte {HELD}.")}),
            )?;
            mcp.call(
                "contextra_hold_set",
                json!({"collection": "akte", "source": "a", "hold_id": "h1",
                       "reason": "Prüfung", "confirm": true}),
            )?;
            held(
                mcp.call("contextra_delete", doc.clone()),
                "contextra_delete",
            )?;
            held(
                mcp.call(
                    "contextra_upsert",
                    json!({"id": "a", "collection": "akte", "text": "neu"}),
                ),
                "contextra_upsert",
            )?;
            held(
                mcp.call("contextra_drop_collection", drop_args.clone()),
                "contextra_drop_collection",
            )?;
            let query = json!({"query": HELD, "collection": "akte", "k": 5});
            let found = mcp.call("contextra_search", query.clone())?;
            ensure(
                !containing(&hits(&found)?, HELD).is_empty(),
                format!("T-08 MCP: gehaltenes Dokument fort: {found}"),
            )?;

            let erased = mcp.call(
                "contextra_erase",
                json!({"scope": "document", "collection": "akte", "id": "a",
                       "confirm": true, "reason": "user_request"}),
            )?;
            ensure(
                field(&erased, "state") == Some("restricted")
                    && flag(&erased, "purged") == Some(false)
                    && flag(&erased, "ok") == Some(false),
                format!("T-08 MCP erase unter Hold: {erased}"),
            )?;
            let status = mcp.call(
                "contextra_erase_status",
                json!({"collection": "akte", "id": "a"}),
            )?;
            ensure(
                field(&status, "state") == Some("restricted"),
                format!("T-08 MCP erase_status unter Hold: {status}"),
            )?;
            held(
                mcp.call("contextra_drop_collection", drop_args.clone()),
                "contextra_drop_collection nach erase",
            )?;
        }
        store.on_disk(&[HELD], "T-08 MCP unter Hold")?;
        store.exit(EXIT_POLICY, &["drop-collection", "akte"])?;
        store.exit(EXIT_POLICY, &["erase-tenant"])?;
        store.exit(EXIT_POLICY, &["verify-erased", "a", "--collection", "akte"])?;
        store.on_disk(&[HELD], "T-08 nach abgelehnten CLI-Wegen")?;

        {
            let mut mcp = store.mcp(&[], &["--allow-erase"])?;
            let released = mcp.call(
                "contextra_hold_release",
                json!({"collection": "akte", "source": "a", "hold_id": "h1", "confirm": true}),
            )?;
            ensure(
                released.get("holds") == Some(&json!([])),
                format!("T-08 MCP release: {released}"),
            )?;
        }
        store.exit(0, &["verify-erased", "a", "--collection", "akte"])?;
        store.gone(&[HELD], "T-08 MCP nach release")?;
    }
    Ok(())
}

// --- L-8: Collection- und Mandantenlöschung erfüllen `L-1`, `L-3`, `L-5` ----------------

#[test]
fn t07_drop_collection_und_erase_tenant_ohne_reste() -> Res {
    const LIVE: &str = "kqzt07dropvwx";
    const RETIRED: &str = "kqzt07weichvwx";
    const MAIN: &str = "kqzt07hauptvwx";
    const VIA_MCP: &str = "kqzt07zweitvwx";

    for encrypted in [false, true] {
        let store = Store::new(encrypted)?;
        {
            let mut mcp = store.mcp(&[], &[])?;
            for name in ["akte", "zweit"] {
                mcp.call("contextra_create_collection", json!({"name": name}))?;
            }
            for (id, collection, canary) in [
                ("a", "akte", LIVE),
                ("b", "akte", RETIRED),
                ("c", "default", MAIN),
                ("d", "zweit", VIA_MCP),
            ] {
                mcp.call(
                    "contextra_insert",
                    json!({"id": id, "collection": collection, "text": format!("Akte {canary}.")}),
                )?;
            }
            mcp.call(
                "contextra_delete",
                json!({"id": "b", "collection": "akte", "confirm": true}),
            )?;
        }
        store.on_disk(&[LIVE, RETIRED, MAIN, VIA_MCP], "T-07 vor drop")?;

        store.exit(2, &["drop-collection", "default"])?;
        store.on_disk(&[MAIN], "T-07 nach abgelehntem drop default")?;

        let dropped = store.json(0, &["drop-collection", "akte"])?;
        ensure(
            stage_is(&dropped, "purged"),
            format!("T-07 drop-collection: {dropped}"),
        )?;
        store.gone(&[LIVE, RETIRED], "T-07 nach drop-collection")?;
        store.on_disk(&[MAIN, VIA_MCP], "T-07: drop-collection zu breit")?;

        {
            let mut mcp = store.mcp(&[], &["--allow-erase"])?;
            let reply = mcp.call(
                "contextra_drop_collection",
                json!({"collection": "zweit", "confirm": true}),
            )?;
            ensure(
                flag(&reply, "ok") == Some(true) && field(&reply, "stage") == Some("purged"),
                format!("T-07 MCP drop_collection: {reply}"),
            )?;
        }
        store.gone(&[VIA_MCP], "T-07 nach contextra_drop_collection")?;
        ensure(store.finds(MAIN)?, store.phase("T-07: default verloren"))?;

        let tenant = store.json(0, &["erase-tenant"])?;
        ensure(
            stage_is(&tenant, "purged"),
            format!("T-07 erase-tenant: {tenant}"),
        )?;
        store.gone(&[LIVE, RETIRED, MAIN, VIA_MCP], "T-07 nach erase-tenant")?;
    }
    Ok(())
}

// --- L-4: Löschfrist mit gestellter Wanduhr ---------------------------------------------

#[cfg(target_os = "linux")]
mod frist {
    use std::thread;
    use std::time::{Duration, Instant};

    use contextra_e2e::uhr::Uhr;

    use super::*;

    const RETIRED: &str = "kqzt09fristvwx";
    const KEPT: &str = "bleibtbestehent09";
    const HOUR: i64 = 3600;
    /// Über der halben Frist von `regulated` (12 h), weit unter der von `standard` (84 h).
    const HALF_REGULATED: i64 = 13 * HOUR;

    fn retired_store(encrypted: bool) -> Res<Store> {
        let store = Store::new(encrypted)?;
        let source = store.file("frist.md", &format!("Akte {RETIRED}."))?;
        store.file("bleibt.md", &format!("Vermerk {KEPT}."))?;
        store.ingest()?;
        store.exit(0, &["delete", &source])?;
        store.on_disk(&[RETIRED], "T-09 nach delete")?;
        Ok(store)
    }

    /// `doctor` meldet überfällig Zurückgezogenes nach der Frist des Profils, auch bei
    /// zurückgestellter Uhr. Wird `--profile` ignoriert oder die Uhr nicht gelesen, ist das rot.
    #[test]
    fn t09_doctor_misst_die_frist_des_profils() -> Res {
        let uhr = Uhr::bauen()?;
        for encrypted in [false, true] {
            let store = retired_store(encrypted)?;
            for (profile, offset, code) in [
                ("regulated", 0, 0),
                ("regulated", 23 * HOUR, 0),
                ("regulated", 25 * HOUR, 7),
                ("standard", 25 * HOUR, 0),
                ("standard", 8 * 24 * HOUR, 7),
                ("standard", -HOUR, 7),
            ] {
                let args = ["doctor", "--profile", profile, "--json"];
                let out = store.run_env(&uhr.env(offset)?, &args)?;
                let what = store.phase(&format!("T-09 doctor {profile} {offset:+} s"));
                let report = expect(&out, code, &what)?;
                let report: Value = serde_json::from_str(&report)
                    .map_err(|e| format!("{what}: kein JSON ({e}): {report}"))?;
                ensure(
                    report
                        .get("retired_records")
                        .and_then(Value::as_u64)
                        .is_some_and(|n| n >= 1),
                    format!("{what}: {report}"),
                )?;
            }
            // `doctor` ist lesend: Die Daten liegen noch da.
            store.on_disk(&[RETIRED], "T-09 nach doctor")?;
        }
        Ok(())
    }

    /// Der nächste Aufruf nach einem Neustart holt die Frist nach (`INV-DELETE-5`).
    #[test]
    fn t09_naechster_aufruf_entfernt_ueberfaelliges() -> Res {
        let uhr = Uhr::bauen()?;
        for encrypted in [false, true] {
            for (profile, offset, purged) in [
                ("regulated", HALF_REGULATED, true),
                ("standard", HALF_REGULATED, false),
                ("standard", 89 * HOUR, true),
            ] {
                let store = retired_store(encrypted)?;
                let args = ["search", KEPT, "--profile", profile];
                let out = store.run_env(&uhr.env(offset)?, &args)?;
                let what = format!("T-09 search {profile} {offset:+} s");
                expect(&out, 0, &store.phase(&what))?;
                if purged {
                    let verify =
                        store.json(0, &["verify-erased", &utf8(&store.root.join("frist.md"))?])?;
                    ensure(
                        field(&verify, "evidence") == Some("purged"),
                        format!("{what}: {verify}"),
                    )?;
                    store.gone(&[RETIRED], &what)?;
                } else {
                    store.exit(7, &["verify-erased", &utf8(&store.root.join("frist.md"))?])?;
                    store.on_disk(&[RETIRED], &what)?;
                }
                ensure(store.finds(KEPT)?, format!("{what}: Behaltenes fort"))?;
            }
        }
        Ok(())
    }

    /// Ruhender Store: Der MCP-Server bereinigt Überfälliges ohne jede Anfrage.
    #[test]
    fn t09_ruhender_mcp_server_entfernt_ueberfaelliges() -> Res {
        let uhr = Uhr::bauen()?;
        for (profile, purged) in [("regulated", true), ("standard", false)] {
            let store = retired_store(false)?;
            let env = uhr.env(HALF_REGULATED)?;
            let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let server = store.mcp(&env, &["--profile", profile])?;
            // Während der Server schreibt, kann eine Datei zwischen Liste und Lesen verschwinden;
            // ein Fehler der Suche zählt deshalb nur als „noch nicht sauber“.
            // Frist nach Wanduhr, nicht nach Durchläufen: Eine Suche kann Sekunden dauern.
            #[expect(clippy::disallowed_methods, reason = "Testharness: Frist messen")]
            let deadline = Instant::now() + Duration::from_secs(10);
            let clean = loop {
                let clean = assert_absent(store.data.path(), &[RETIRED], &[], "ruhend").is_ok();
                #[expect(clippy::disallowed_methods, reason = "Testharness: Frist messen")]
                let abgelaufen = Instant::now() >= deadline;
                if clean || abgelaufen {
                    break clean;
                }
                thread::sleep(Duration::from_millis(100));
            };
            drop(server);
            ensure(
                clean == purged,
                format!("T-09 ruhender Server {profile}: bereinigt = {clean}"),
            )?;
            if purged {
                store.gone(&[RETIRED], "T-09 ruhender Server")?;
            } else {
                store.on_disk(&[RETIRED], "T-09 ruhender Server standard")?;
            }
        }
        Ok(())
    }

    /// Die Frist gilt auch für überschriebene Fassungen lebender Dokumente.
    #[test]
    fn t09_altfassung_faellt_unter_die_frist() -> Res {
        const OLD: &str = "kqzt09altvwx";
        const NEW: &str = "neuefassungt09";

        let uhr = Uhr::bauen()?;
        for encrypted in [false, true] {
            let store = Store::new(encrypted)?;
            store.file("akte.md", &format!("Akte {OLD}."))?;
            store.ingest()?;
            thread::sleep(Duration::from_millis(1100));
            store.file("akte.md", &format!("Akte {NEW}."))?;
            store.ingest()?;
            store.on_disk(&[OLD], "T-09 Altfassung vor Fristlauf")?;

            let env = uhr.env(25 * HOUR)?;
            let out = store.run_env(&env, &["doctor", "--profile", "regulated"])?;
            expect(&out, 7, &store.phase("T-09 doctor bei Altfassung"))?;

            let env = uhr.env(HALF_REGULATED)?;
            let out = store.run_env(&env, &["search", NEW, "--profile", "regulated"])?;
            expect(&out, 0, &store.phase("T-09 Fristlauf Altfassung"))?;
            // Verschlüsselt der einzige Nachweis: Nichts ist mehr überfällig.
            let env = uhr.env(25 * HOUR)?;
            let out = store.run_env(&env, &["doctor", "--profile", "regulated"])?;
            expect(&out, 0, &store.phase("T-09 doctor nach Fristlauf"))?;
            store.gone(&[OLD], "T-09 Altfassung nach Fristlauf")?;
            ensure(
                store.finds(NEW)?,
                store.phase("T-09: lebende Fassung verloren"),
            )?;
        }
        Ok(())
    }
}
