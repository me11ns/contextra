//! Eine Zeile je [`ContextraError`]-Variante: Beispiel, Fehlerklasse (`D-110`).
//!
//! Die Tabelle liegt im Crate und nicht unter `tests/`: `#[non_exhaustive]` erzwingt außerhalb des
//! Crates einen Platzhalterarm, und mit ihm fiele eine fehlende Variante nicht auf. Hier entsteht
//! aus denselben Zeilen ein `match` ohne Platzhalter. Eine Variante ohne Zeile übersetzt deshalb
//! nicht, und jede Zeile durchläuft alle Tests dieses Moduls.
#![allow(deprecated)] // Auch veraltete Varianten brauchen eine Klasse.

use crate::error::{
    ContextraError, ErrorClass, FsClass, ModelMismatchDetail, PoisonCauseKind,
    SegmentCorruptDetail, TimeoutDetail, WalTailAmbiguousDetail,
};

struct Zeile {
    /// Name der Variante, unter dem die Zeile eingetragen ist.
    variante: &'static str,
    fehler: ContextraError,
    klasse: ErrorClass,
}

macro_rules! fehler_tabelle {
    ($($variante:ident => $beispiel:expr, $klasse:ident;)+) => {
        /// Bewusst ohne Platzhalterarm, siehe Moduldokumentation.
        fn variante(fehler: &ContextraError) -> &'static str {
            match fehler {
                $(ContextraError::$variante { .. } => stringify!($variante),)+
            }
        }

        fn zeilen() -> Vec<Zeile> {
            vec![$(Zeile {
                variante: stringify!($variante),
                fehler: $beispiel,
                klasse: ErrorClass::$klasse,
            }),+]
        }
    };
}

fehler_tabelle! {
    Internal => ContextraError::Internal("x".into()), Internal;
    InvalidInput => ContextraError::InvalidInput("x".into()), Input;
    NotFound => ContextraError::NotFound("x".into()), NotFound;
    PolicyViolation => ContextraError::PolicyViolation("x".into()), Input;
    Storage => ContextraError::Storage("x".into()), Internal;
    Io => ContextraError::Io(std::io::Error::other("x")), Internal;
    WalCorruption => ContextraError::wal_corruption(1, "x"), Integrity;
    ChecksumMismatch => ContextraError::checksum_mismatch("f", 1), Integrity;
    Transaction => ContextraError::Transaction("x".into()), Internal;
    TransactionTimeout => ContextraError::TransactionTimeout { tx_id: 1, elapsed_ms: 1 },
        Deadline;
    Conflict => ContextraError::Conflict("x".into()), Conflict;
    InvalidSequenceNumber => ContextraError::InvalidSequenceNumber(1),
        Internal;
    Index => ContextraError::Index("x".into()), Internal;
    EmbeddingDimensionMismatch => ContextraError::EmbeddingDimensionMismatch { expected: 2, got: 3 },
        Input;
    HnswConnectivityDegraded => ContextraError::HnswConnectivityDegraded { deleted_ratio: 0.5 },
        Degraded;
    Text => ContextraError::Text("x".into()), Internal;
    MemoryBudgetExceeded => ContextraError::MemoryBudgetExceeded { used_mb: 2, limit_mb: 1 },
        Internal;
    Sandbox => ContextraError::Sandbox("x".into()), Internal;
    MemoryLimitExceeded => ContextraError::MemoryLimitExceeded("x".into()),
        Internal;
    SandboxTimeout => ContextraError::SandboxTimeout("x".into()), Deadline;
    Timeout => ContextraError::Timeout(Box::new(TimeoutDetail {
        operation: "o".into(),
        timeout_ms: 1,
    })), Deadline;
    Serialization => ContextraError::Serialization("x".into()), Internal;
    Json => ContextraError::Json(<serde_json::Error as serde::de::Error>::custom("x")),
        Internal;
    Crypto => ContextraError::Crypto("x".into()), Internal;
    CheckpointNotFound => ContextraError::CheckpointNotFound, NotFound;
    Cluster => ContextraError::Cluster("x".into()), Internal;
    ParseError => ContextraError::ParseError("x".into()), Input;
    CapabilityUnsupported => ContextraError::capability_unsupported("c", "r"),
        Input;
    SnapshotUnsupportedForSignal => ContextraError::SnapshotUnsupportedForSignal("s".into()),
        Input;
    StaleRead => ContextraError::StaleRead("x".into()), Conflict;
    LimitExceeded => ContextraError::limit_exceeded(1, "c"), Input;
    ModelLoad => ContextraError::model_load("p", "r"), Internal;
    OrphanedVectorReference => ContextraError::orphaned_vector_reference("d", "i"),
        Integrity;
    // Gruppencommit: Der Commit kann trotz abgelaufener Wartezeit dauerhaft werden; wer das
    // als abgebrochen liest, hebt z. B. eine Löschsperre zu Unrecht auf.
    CommitTimeout => ContextraError::CommitTimeout { tx_id: 1 }, OutcomeUnknown;
    KvDeleteModeConfig => ContextraError::KvDeleteModeConfig("x"), Input;
    KvQuantization => ContextraError::KvQuantization("x".into()), Internal;
    DurabilityConfig => ContextraError::DurabilityConfig("x".into()), Input;
    Plugin => ContextraError::Plugin("x".into()), Internal;
    WalTruncationDetected => ContextraError::wal_truncation_detected([0; 32], [1; 32]),
        Integrity;
    CrossDeviceLink => ContextraError::cross_device_link("a", "b"), Internal;
    Erased => ContextraError::Erased, NotFound;
    Poisoned => ContextraError::Poisoned { cause: PoisonCauseKind::FsyncFailed },
        Integrity;
    DurabilityOutcomeUnknown => ContextraError::DurabilityOutcomeUnknown { reason: "x".into() },
        OutcomeUnknown;
    AlreadyLocked => ContextraError::AlreadyLocked { path: "p".into() }, Conflict;
    DirSyncUnavailable => ContextraError::DirSyncUnavailable { path: "p".into() },
        Internal;
    ModelMismatch => ContextraError::ModelMismatch(Box::new(ModelMismatchDetail {
        collection: "c".into(),
        stored: "a".into(),
        offered: "b".into(),
    })), Input;
    Overloaded => ContextraError::Overloaded { retry_after_ms: 5 }, Overloaded;
    ReadOnlyDegraded => ContextraError::ReadOnlyDegraded, Degraded;
    UnsupportedFilesystem => ContextraError::UnsupportedFilesystem { class: FsClass::Network },
        Input;
    UnsupportedStoreVersion => ContextraError::UnsupportedStoreVersion { found: "5".into() },
        Integrity;
    WalTailAmbiguous => ContextraError::WalTailAmbiguous(Box::new(WalTailAmbiguousDetail {
        segment: 0,
        offset: 0,
        reason: "x".into(),
    })), Integrity;
    WalApplyFailed => ContextraError::WalApplyFailed { seq: 1 }, Integrity;
    SnapshotExpired => ContextraError::SnapshotExpired { seq: 1 }, Expired;
    SegmentCorrupt => ContextraError::SegmentCorrupt(Box::new(SegmentCorruptDetail {
        file: "f".into(),
        block: 0,
        reason: "x".into(),
    })), Integrity;
    ReplayBudgetExceeded => ContextraError::ReplayBudgetExceeded { needed: 2, limit: 1 },
        Internal;
    Closed => ContextraError::Closed, Input;
    EmbeddingUnavailable => ContextraError::EmbeddingUnavailable("x".into()),
        Degraded;
    EmbeddingFailed => ContextraError::EmbeddingFailed("x".into()), Internal;
    Panic => ContextraError::Panic("x".into()), Internal;
    // Lesen bleibt möglich, Schreiben und Löschen nicht: eingeschränkter Betrieb, kein Defekt.
    ReadOnlyFilesystem => ContextraError::ReadOnlyFilesystem, Degraded;
    // Der Store bleibt vergiftet; der Aufrufer darf dem Handle nicht trauen, wie bei `Poisoned`.
    ColdReloadRequiresDirectIo => ContextraError::ColdReloadRequiresDirectIo,
        Integrity;
    NoStateAtTime => ContextraError::NoStateAtTime { unix_ms: 1 }, NotFound;
}

/// Schützt vor einer Zeile, deren Beispiel eine andere Variante baut als die eingetragene.
#[test]
fn jede_zeile_prueft_ihre_eigene_variante() {
    for z in zeilen() {
        assert_eq!(variante(&z.fehler), z.variante);
    }
}

#[test]
fn error_class_covers_all_variants() {
    for z in zeilen() {
        assert_eq!(z.fehler.class(), z.klasse, "falsche Klasse: {:?}", z.fehler);
    }
}

#[test]
fn only_overloaded_is_retryable() {
    for z in zeilen() {
        assert_eq!(
            z.fehler.class().retryable(),
            z.klasse == ErrorClass::Overloaded,
            "{:?}",
            z.fehler
        );
    }
}

#[test]
fn display_und_debug_covers_all_variants() {
    for z in zeilen() {
        assert!(!z.fehler.to_string().is_empty(), "{}", z.variante);
        assert!(!format!("{:?}", z.fehler).is_empty(), "{}", z.variante);
    }
}
