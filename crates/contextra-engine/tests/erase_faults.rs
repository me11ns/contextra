//! Störungen an jeder mutierenden I/O-Operation der Löschwege (`L-2`, `L-3`, `L-5`):
//! `EIO`/`ENOSPC` bei `erase`, Absturz bei `drop_collection` und `erase_tenant`, jeweils im
//! Klartext- und im verschlüsselten Store. Regel: nie `Purged` bei verbliebenen Daten; nach
//! dem Neustart ist die Löschung abgeschlossen oder nie begonnen und wiederholbar.
//!
//! Im Regellauf prüft Klartext jeden Punkt, verschlüsselt (Schlüsselableitung je Öffnen) eine
//! Stichprobe. `CONTEXTRA_MATRIX_SCHRITT` (beim Übersetzen gelesen) setzt die Schrittweite.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

#[allow(dead_code)]
#[path = "support/loeschmatrix.rs"]
mod matrix;
mod support;

use std::time::Duration;

use contextra_engine::{Engine, EraseOptions, EraseStage, ErasureEvidence};
use contextra_testkit::crash_vfs::{CrashPolicy, ErrKind};
use contextra_types::{CollectionName, ContextraError, TenantId};
use support::*;

const AKTE: &str = "akte";
const ZWEIT: &str = "zweit";
const FREMD: TenantId = TenantId(2);
/// Gleichzeitig geprüfte Punkte; jeder hat sein eigenes Dateisystem.
const PARALLEL: u64 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ziel {
    Dokument,
    Collection,
    Mandant,
}

#[derive(Debug, Clone, Copy)]
enum Stoerung {
    Absturz,
    Fehler(ErrKind),
}

fn sammlung(s: &str) -> CollectionName {
    CollectionName::try_new(s.to_string()).unwrap()
}

/// Collection mit den Kanarien.
fn betroffen(ziel: Ziel) -> CollectionName {
    match ziel {
        Ziel::Collection => sammlung(AKTE),
        Ziel::Dokument | Ziel::Mandant => name(),
    }
}

async fn nachbar(engine: &Engine, tenant: TenantId, col: &str) {
    let handle = engine
        .create_collection(tenant, sammlung(col), matrix::DIM, b"fp-v1")
        .await
        .unwrap();
    let mut doc = matrix::nachbar_dokument();
    doc.collection = sammlung(col);
    handle.upsert(doc).await.unwrap();
}

async fn anlegen(env: &matrix::Umgebung, ziel: Ziel) -> Engine {
    let engine = Engine::open(env.config()).await.unwrap();
    match ziel {
        Ziel::Dokument => {}
        Ziel::Collection => nachbar(&engine, TenantId::SYSTEM, "default").await,
        Ziel::Mandant => {
            nachbar(&engine, TenantId::SYSTEM, ZWEIT).await;
            nachbar(&engine, FREMD, "default").await;
        }
    }
    let col = engine
        .create_collection(TenantId::SYSTEM, betroffen(ziel), matrix::DIM, b"fp-v1")
        .await
        .unwrap();
    matrix::befuellen_in(&engine, &col, &betroffen(ziel)).await;
    engine
}

/// Der Löschaufruf; das Ergebnis ist die niedrigste gemeldete Stufe.
async fn ausfuehren(engine: &Engine, ziel: Ziel) -> contextra_types::Result<EraseStage> {
    let options = EraseOptions::default();
    match ziel {
        Ziel::Dokument => {
            let col = engine.collection(TenantId::SYSTEM, &name()).await?;
            match matrix::loeschen_stufen(&col).await {
                Ok(stufen) => Ok(stufen
                    .into_iter()
                    .find(|s| *s != EraseStage::Purged)
                    .unwrap_or(EraseStage::Purged)),
                Err(e) => Err(e),
            }
        }
        Ziel::Collection => engine
            .drop_collection(TenantId::SYSTEM, &sammlung(AKTE), &options)
            .await
            .map(|o| o.stage),
        Ziel::Mandant => engine
            .erase_tenant(TenantId::SYSTEM, &options)
            .await
            .map(|o| o.stage),
    }
}

/// Zahl der mutierenden Operationen eines ungestörten Laufs, mit Positivkontrolle.
async fn spanne(ziel: Ziel, verschluesselt: bool) -> u64 {
    let (vfs, real) = fresh_vfs(0xFA17);
    let env = matrix::Umgebung {
        dir: real.path().to_path_buf(),
        vfs: Some(vfs.clone()),
        verschluesselt,
    };
    let engine = anlegen(&env, ziel).await;
    matrix::pruefe_positivkontrolle(&matrix::scannen(&env).await, &env);
    let basis = vfs.op_count();
    assert_eq!(ausfuehren(&engine, ziel).await.unwrap(), EraseStage::Purged);
    let spanne = vfs.op_count() - basis;
    matrix::pruefe_sauber(&env, "ungestört").await;
    engine.close().await.unwrap();
    spanne
}

/// Stört die `punkt`-te Operation, startet neu und prüft. Liefert, ob der Aufruf scheiterte.
async fn gestoert(ziel: Ziel, stoerung: Stoerung, punkt: u64, verschluesselt: bool) -> bool {
    let ctx = format!("{ziel:?} {stoerung:?} Op {punkt} verschlüsselt={verschluesselt}");
    let (vfs, real) = fresh_vfs(0xFA17);
    let env = matrix::Umgebung {
        dir: real.path().to_path_buf(),
        vfs: Some(vfs.clone()),
        verschluesselt,
    };
    let engine = anlegen(&env, ziel).await;
    let basis = vfs.op_count();
    match stoerung {
        Stoerung::Absturz => vfs.crash_after(basis + punkt),
        Stoerung::Fehler(errno) => vfs.fail_op(basis + punkt, errno),
    }
    let ergebnis = tokio::time::timeout(Duration::from_secs(30), ausfuehren(&engine, ziel))
        .await
        .unwrap_or_else(|_| panic!("{ctx}: Löschung hängt"));
    let erfolg = matches!(ergebnis, Ok(EraseStage::Purged));
    // Ohne Absturz gilt der gemeldete Stand schon im laufenden Prozess.
    if matches!(stoerung, Stoerung::Fehler(_)) {
        // Nicht lesbar heißt: kein Löscherfolg behauptet.
        let mut belegt = false;
        if ziel == Ziel::Dokument {
            if let Ok(col) = engine.collection(TenantId::SYSTEM, &name()).await {
                belegt = matches!(
                    col.erasure_evidence(&key(matrix::QUELLE)).await,
                    Ok(ErasureEvidence::Purged { .. })
                );
            }
        }
        if erfolg || belegt {
            matrix::pruefe_sauber(&env, &format!("{ctx}: Purged vor dem Neustart")).await;
        }
    }
    vfs.crash_after(0);
    drop(engine);

    let env = matrix::Umgebung {
        vfs: Some(vfs.restart(CrashPolicy::DropUnsynced)),
        ..env
    };
    let engine = Engine::open(env.config())
        .await
        .unwrap_or_else(|e| panic!("{ctx}: Öffnen: {e}"));
    matrix::warte_auf_abschluss(&engine, &ctx).await;

    let col = match engine.collection(TenantId::SYSTEM, &betroffen(ziel)).await {
        Ok(col) => Some(col),
        Err(ContextraError::NotFound(_)) => None,
        Err(e) => panic!("{ctx}: {e}"),
    };
    let lebt = match &col {
        Some(col) => matrix::sichtbar(col, matrix::QUELLE).await,
        None => false,
    };
    assert!(!(erfolg && lebt), "{ctx}: Erfolg gemeldet, Quelle lebt");
    if col.is_none() {
        // Ist die Collection fort, ist sie ohne weiteren Aufruf restlos fort.
        matrix::pruefe_sauber(&env, &format!("{ctx}: ohne Wiederholung")).await;
    }
    let wiederholen = match ziel {
        Ziel::Dokument => lebt,
        Ziel::Collection => col.is_some(),
        Ziel::Mandant => !erfolg,
    };
    if wiederholen {
        assert!(
            !erfolg,
            "{ctx}: Erfolg gemeldet, Ziel besteht: {ergebnis:?}"
        );
        let neu = ausfuehren(&engine, ziel)
            .await
            .unwrap_or_else(|e| panic!("{ctx}: Wiederholung: {e}"));
        assert_eq!(neu, EraseStage::Purged, "{ctx}: Wiederholung");
        matrix::warte_auf_abschluss(&engine, &ctx).await;
    }

    matrix::pruefe_sauber(&env, &ctx).await;
    let logisch = matrix::logische_sicht(&engine, &env).await;
    assert!(logisch.treffer.is_empty(), "{ctx}: {:?}", logisch.treffer);
    let (tenant, rest) = match ziel {
        Ziel::Dokument | Ziel::Collection => (TenantId::SYSTEM, "default"),
        Ziel::Mandant => (FREMD, "default"),
    };
    let bleibt = engine.collection(tenant, &sammlung(rest)).await.unwrap();
    assert!(
        matrix::sichtbar_fuer(&bleibt, tenant, matrix::NACHBAR).await,
        "{ctx}: Nachbar fehlt"
    );
    if ziel == Ziel::Mandant {
        let offen = engine.collections(TenantId::SYSTEM).await.unwrap();
        assert!(offen.is_empty(), "{ctx}: {offen:?}");
    }
    drop((col, bleibt));
    engine
        .close()
        .await
        .unwrap_or_else(|e| panic!("{ctx}: Schließen: {e}"));
    !erfolg
}

async fn matrix_lauf(ziel: Ziel, stoerung: Stoerung, verschluesselt: bool, schritt: u64) {
    let schritt = option_env!("CONTEXTRA_MATRIX_SCHRITT")
        .map_or(schritt, |s| s.parse().unwrap())
        .max(1);
    let ende = spanne(ziel, verschluesselt).await;
    let punkte: Vec<u64> = (1..=ende)
        .step_by(usize::try_from(schritt).unwrap())
        .collect();
    let mut gescheitert = 0u32;
    for block in punkte.chunks(usize::try_from(PARALLEL).unwrap()) {
        let mut lauf = tokio::task::JoinSet::new();
        for &punkt in block {
            // Beim Absturz zählt auch der Punkt vor der ersten Operation.
            let punkt = match stoerung {
                Stoerung::Absturz => punkt - 1,
                Stoerung::Fehler(_) => punkt,
            };
            lauf.spawn(gestoert(ziel, stoerung, punkt, verschluesselt));
        }
        while let Some(res) = lauf.join_next().await {
            let fehl = res.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));
            gescheitert += u32::from(fehl);
        }
    }
    eprintln!(
        "[störung] {ziel:?} {stoerung:?} verschlüsselt={verschluesselt}: {} Punkte, \
         {gescheitert} gescheitert",
        punkte.len()
    );
    // Positivkontrolle: Die Störung wirkt.
    assert!(gescheitert > 0, "{ziel:?} {stoerung:?}: nie gescheitert");
}

macro_rules! lauf {
    ($test:ident, $ziel:ident, $stoerung:expr, $verschluesselt:expr, $schritt:expr) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $test() {
            matrix_lauf(Ziel::$ziel, $stoerung, $verschluesselt, $schritt).await;
        }
    };
}

lauf!(
    erase_klartext_eio,
    Dokument,
    Stoerung::Fehler(ErrKind::Io),
    false,
    1
);
lauf!(
    erase_klartext_enospc,
    Dokument,
    Stoerung::Fehler(ErrKind::NoSpace),
    false,
    1
);
lauf!(
    erase_verschluesselt_eio,
    Dokument,
    Stoerung::Fehler(ErrKind::Io),
    true,
    11
);
lauf!(
    erase_verschluesselt_enospc,
    Dokument,
    Stoerung::Fehler(ErrKind::NoSpace),
    true,
    13
);
lauf!(
    drop_collection_klartext_absturz,
    Collection,
    Stoerung::Absturz,
    false,
    1
);
lauf!(
    drop_collection_verschluesselt_absturz,
    Collection,
    Stoerung::Absturz,
    true,
    11
);
lauf!(
    erase_tenant_klartext_absturz,
    Mandant,
    Stoerung::Absturz,
    false,
    1
);
lauf!(
    erase_tenant_verschluesselt_absturz,
    Mandant,
    Stoerung::Absturz,
    true,
    17
);
