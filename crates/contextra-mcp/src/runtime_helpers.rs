//! Gemeinsame Laufzeit- und Formatierungshilfen für die Binaries `contextra` und
//! `contextra-mcp-server`.
//!
//! Hält ausschließlich exakt geteilte Logik ohne zusätzliche Abhängigkeiten:
//! - Auflösung des Datenverzeichnisses (`APP_DIR`, `LEGACY_DIR`, `DATA_DIR_VAR`,
//!   `Platform`, `resolve_data_dir`),
//! - Registrierung der Abbruchsignale (`shutdown_signal`),
//! - Klassifikation eines `close()`-Konflikts (`EXIT_FINDING`, `close_conflict_message`),
//! - kanonische Lösch-Labels (`disk_check_label`, `stage_label`, `has_legal_hold`,
//!   `held_stage`, `shown_stage`, `exception_labels`, `report_exceptions`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use contextra::{DiskCheck, EraseReport, EraseStage, NotCheckable};
use contextra_types::{ContextraError, ErasureException};

/// Exit-Code bei nicht belegter Löschung bzw. verbliebenen Resten (`SPEC §9.3`).
pub const EXIT_FINDING: u8 = 7;

/// Name des Datenverzeichnisses im Standardpfad.
pub const APP_DIR: &str = "contextra";

/// Veraltetes Datenverzeichnis früherer Versionen im Arbeitsverzeichnis.
pub const LEGACY_DIR: &str = "contextra_data";

/// Umgebungsvariable für das Datenverzeichnis.
pub const DATA_DIR_VAR: &str = "CONTEXTRA_DATA_DIR";

/// Zielplattform für die Bestimmung des Standard-Datenverzeichnisses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    MacOs,
    Windows,
}

impl Platform {
    /// Plattform des laufenden Binaries.
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }
}

/// Ursache, warum das Datenverzeichnis nicht aufgelöst werden konnte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataDirError {
    /// Im Arbeitsverzeichnis liegt noch das veraltete `contextra_data`.
    LegacyDirFound,
    /// Eine benötigte Umgebungsvariable (`HOME` bzw. `LOCALAPPDATA`) fehlt oder ist leer.
    MissingEnvVar(&'static str),
    /// `std::path::absolute` ist fehlgeschlagen.
    AbsoluteFailed { path: PathBuf, reason: String },
}

/// Löst das Datenverzeichnis auf: Argument vor `CONTEXTRA_DATA_DIR` vor Standardpfad.
///
/// `cwd` dient nur dem Legacy-Hinweis: liegt dort ein altes `contextra_data`, ohne dass
/// ein Pfad angegeben wurde, bricht die Auflösung ab, statt still zu wechseln.
///
/// # Errors
/// [`DataDirError`], wenn `HOME`/`LOCALAPPDATA` fehlt, das Legacy-Verzeichnis gefunden
/// wurde oder der Pfad nicht absolut auflösbar ist.
pub fn resolve_data_dir(
    arg: Option<PathBuf>,
    env: &BTreeMap<String, String>,
    platform: Platform,
    cwd: &Path,
) -> Result<PathBuf, DataDirError> {
    let path = match arg {
        Some(path) => path,
        None => match env.get(DATA_DIR_VAR).filter(|v| !v.is_empty()) {
            Some(value) => PathBuf::from(value),
            None => {
                if cwd.join(LEGACY_DIR).exists() {
                    return Err(DataDirError::LegacyDirFound);
                }
                default_data_dir(env, platform)?
            }
        },
    };
    std::path::absolute(&path).map_err(|e| DataDirError::AbsoluteFailed {
        path,
        reason: e.to_string(),
    })
}

/// Standardpfad je Plattform.
///
/// # Errors
/// [`DataDirError::MissingEnvVar`], wenn `HOME` bzw. `LOCALAPPDATA` fehlt oder leer ist.
pub fn default_data_dir(
    env: &BTreeMap<String, String>,
    platform: Platform,
) -> Result<PathBuf, DataDirError> {
    let non_empty = |key: &str| env.get(key).filter(|v| !v.is_empty());
    let base = match platform {
        Platform::Linux => match non_empty("XDG_DATA_HOME").filter(|v| v.starts_with('/')) {
            Some(xdg) => PathBuf::from(xdg),
            None => {
                let home = non_empty("HOME").ok_or(DataDirError::MissingEnvVar("HOME"))?;
                PathBuf::from(home).join(".local/share")
            }
        },
        Platform::MacOs => {
            let home = non_empty("HOME").ok_or(DataDirError::MissingEnvVar("HOME"))?;
            PathBuf::from(home).join("Library/Application Support")
        }
        Platform::Windows => {
            let local =
                non_empty("LOCALAPPDATA").ok_or(DataDirError::MissingEnvVar("LOCALAPPDATA"))?;
            PathBuf::from(local)
        }
    };
    Ok(base.join(APP_DIR))
}

/// Meldung für einen `Conflict`-Fehler beim Schließen nach erfolgreichem Auftrag.
///
/// `Conflict` bedeutet hier: Das Geschriebene ist dauerhaft, aber gelöschte Daten liegen
/// noch auf der Platte (`L-4`, Exit [`EXIT_FINDING`]). `None` bei allen anderen Fehlern.
pub fn close_conflict_message(error: &ContextraError) -> Option<String> {
    if matches!(error, ContextraError::Conflict(_)) {
        Some(format!(
            "Geschriebenes ist dauerhaft, aber gelöschte Daten liegen noch auf der Platte: {error}"
        ))
    } else {
        None
    }
}

/// Registriert `SIGTERM` und `SIGINT` (Unix) bzw. `ctrl_c` (sonst), damit der Server wie
/// bei EOF geordnet mit `close()` beendet wird.
///
/// # Errors
/// Gibt den `std::io::Error` zurück, falls ein Signal-Handler nicht eingerichtet werden kann.
#[cfg(unix)]
pub fn shutdown_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        tracing::info!("Abbruchsignal erhalten, Server schließt");
    })
}

/// Nicht-Unix-Variante von [`shutdown_signal`].
///
/// # Errors
/// Gibt stets `Ok` zurück; Fehler von `ctrl_c()` werden protokolliert.
#[cfg(not(unix))]
pub fn shutdown_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    Ok(async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %e, "Signalbehandlung ausgefallen");
            std::future::pending::<()>().await;
        }
    })
}

/// Ergebnis des Plattenscans. Er sucht nur Stichproben der gelöschten Texte, deshalb nie
/// ein bloßes `clean`.
pub fn disk_check_label(check: DiskCheck) -> &'static str {
    match check {
        DiskCheck::NotPossible(NotCheckable::Encrypted) => "not_possible:encrypted",
        DiskCheck::NotPossible(NotCheckable::TextTooShort) => "not_possible:text_too_short",
        DiskCheck::NotPossible(NotCheckable::NotConfirmed) => "not_possible:not_confirmed",
        DiskCheck::NotPossible(NotCheckable::SharedText) => "not_possible:shared_text",
        DiskCheck::Clean { .. } => "sample_clean",
        DiskCheck::Residue { .. } => "residue",
    }
}

/// Kanonische Bezeichnung einer [`EraseStage`].
pub fn stage_label(stage: EraseStage) -> &'static str {
    match stage {
        EraseStage::Retired => "retired",
        EraseStage::Gated => "gated",
        EraseStage::CryptoErased => "crypto_erased",
        EraseStage::Purging => "purging",
        EraseStage::Purged => "purged",
        EraseStage::Restricted => "restricted",
    }
}

/// Prüft, ob die Ausnahmeliste eine aktive Aufbewahrungssperre (`LegalHold`) enthält.
pub fn has_legal_hold(exceptions: &[ErasureException]) -> bool {
    exceptions
        .iter()
        .any(|e| matches!(e, ErasureException::LegalHold { .. }))
}

/// Unter einer Sperre ist die Stufe nie `purged` (`L-8`, `B-872`), auch wenn der Beleg
/// es behauptet.
pub fn held_stage(
    stage: Option<EraseStage>,
    exceptions: &[ErasureException],
) -> Option<EraseStage> {
    if has_legal_hold(exceptions) {
        Some(EraseStage::Restricted)
    } else {
        stage
    }
}

/// Wie [`held_stage`], für optionale Ausnahmelisten (z. B. `VerifyReport`).
pub fn shown_stage(
    stage: Option<EraseStage>,
    exceptions: Option<&[ErasureException]>,
) -> Option<EraseStage> {
    held_stage(stage, exceptions.unwrap_or_default())
}

/// Formatiert eine Ausnahmeliste als Zeichenketten.
pub fn exception_labels(exceptions: &[ErasureException]) -> Vec<String> {
    exceptions.iter().map(|e| format!("{e:?}")).collect()
}

/// Ausnahmen eines Löschberichts. Ein Beleg ohne Liste macht sie unvollständig: Dann steht
/// `unknown` darin, nie nur eine leere Liste (`B-742`).
pub fn report_exceptions(report: &EraseReport, unknown: &str) -> Vec<String> {
    let mut labels = exception_labels(&report.exceptions);
    if report.exceptions_unknown {
        labels.push(unknown.to_string());
    }
    labels
}
