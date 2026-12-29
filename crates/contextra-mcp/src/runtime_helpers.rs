//! Gemeinsame Laufzeit- und Formatierungshilfen für die Binaries `contextra` und
//! `contextra-mcp-server`.
//!
//! Hält ausschließlich exakt geteilte Logik ohne zusätzliche Abhängigkeiten:
//! - Öffnen des Stores (`open_store`) und Serverlauf bis zum geordneten `close()`
//!   (`serve_until_closed`),
//! - Auflösung des Datenverzeichnisses (`APP_DIR`, `LEGACY_DIR`, `DATA_DIR_VAR`,
//!   `Platform`, `resolve_data_dir`),
//! - Registrierung der Abbruchsignale (`shutdown_signal`),
//! - Klassifikation eines `close()`-Konflikts (`EXIT_FINDING`, `close_conflict_message`),
//! - kanonische Lösch-Labels (`disk_check_label`, `stage_label`, `has_legal_hold`,
//!   `has_external_copy`, `held_stage`, `shown_stage`, `exception_labels`, `report_exceptions`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use contextra::builder::DeploymentProfile;
use contextra::{
    Contextra, ContextraBuilder, DiskCheck, EraseReport, EraseStage, NotCheckable, PurgeDeadline,
};
use contextra_types::{ContextraError, ErasureException};

use crate::key_source;
use crate::server::McpServer;

/// Zeitlimit für den geordneten Abbau der periodischen Bereinigungsaufgabe (`B-806`).
const PURGE_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

/// Umgebungsvariable für das Betriebsprofil.
pub const PROFILE_VAR: &str = "CONTEXTRA_PROFILE";

/// Löst das Betriebsprofil auf: `arg` vor [`PROFILE_VAR`] vor `Standard` (`B-598`, `B-828`).
/// Ein leerer Wert der Variable gilt als nicht gesetzt.
///
/// # Errors
/// Meldung mit dem unbekannten Namen. Nie still der Standard: Sonst gälte die längere
/// Löschfrist, ohne dass es jemand merkt.
pub fn resolve_profile(
    arg: Option<&str>,
    env: &BTreeMap<String, String>,
) -> Result<DeploymentProfile, String> {
    let raw = arg.or_else(|| {
        env.get(PROFILE_VAR)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    });
    let Some(name) = raw else {
        return Ok(DeploymentProfile::Standard);
    };
    match name.trim().to_ascii_lowercase().as_str() {
        "micro" => Ok(DeploymentProfile::Micro),
        "edge" => Ok(DeploymentProfile::Edge),
        "standard" => Ok(DeploymentProfile::Standard),
        "regulated" => Ok(DeploymentProfile::Regulated),
        _ => Err(format!("unbekanntes Betriebsprofil `{name}`")),
    }
}

/// Labels, die der Betreiber dem Server gibt (`D-232`), kommagetrennt.
pub const ACL_LABELS_VAR: &str = "CONTEXTRA_MCP_ACL_LABELS";

/// Labels aus [`ACL_LABELS_VAR`]; leere Einträge zählen nicht.
#[must_use]
pub fn acl_labels(env: &BTreeMap<String, String>) -> Vec<Box<str>> {
    env.get(ACL_LABELS_VAR)
        .into_iter()
        .flat_map(|list| list.split(','))
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(Box::from)
        .collect()
}

/// Pfad der Löschliste außerhalb des Datenverzeichnisses (`B-782`). Einmal angegeben, merkt
/// ihn sich der Bestand.
pub const DELETION_LIST_VAR: &str = "CONTEXTRA_DELETION_LIST";

/// `1` beginnt eine verlorene Löschliste ausdrücklich neu.
pub const DELETION_LIST_RECREATE_VAR: &str = "CONTEXTRA_DELETION_LIST_RECREATE";

fn with_deletion_list(
    mut builder: ContextraBuilder,
    env: &BTreeMap<String, String>,
) -> ContextraBuilder {
    if let Some(path) = env.get(DELETION_LIST_VAR).filter(|v| !v.is_empty()) {
        builder = builder.with_deletion_list(path);
    }
    if env
        .get(DELETION_LIST_RECREATE_VAR)
        .is_some_and(|v| v == "1")
    {
        builder = builder.recreate_deletion_list();
    }
    builder
}

/// Öffnet den Store für ein Binary: Platz-Reserve (`B-811`, `INV-ENOSPC-1`), Betriebsprofil
/// und Schlüsselquelle der Umgebung; `configure` ergänzt, was nur ein Aufrufer setzt.
///
/// # Errors
/// Ungültige Schlüsselquelle oder Fehler beim Öffnen, samt Hinweis aus
/// [`key_source::explain_open_error`].
pub async fn open_store(
    data_dir: &Path,
    env: &BTreeMap<String, String>,
    profile: DeploymentProfile,
    configure: impl FnOnce(ContextraBuilder) -> ContextraBuilder,
) -> Result<Contextra, ContextraError> {
    let builder = configure(
        contextra::builder(data_dir)
            .with_erase_reserve(true)
            .with_profile(profile),
    );
    key_source::with_key_source(with_deletion_list(builder, env), env)?
        .build()
        .await
        .map_err(|e| key_source::explain_open_error(e, env))
}

/// Woran [`serve_until_closed`] gescheitert ist.
#[derive(Debug)]
pub enum ServeError {
    /// Der Stdio-Transport brach ab; ein zusätzlicher Abschlussfehler steht im Log.
    Transport(String),
    /// Die Schleife endete geordnet, `close()` nicht.
    Close(ContextraError),
}

/// Lauf der Binaries: Stdio-Schleife samt Bereinigungsaufgabe bis EOF oder `stop`, danach
/// Aufgaben beenden und die Datenbank schließen. Mit `backfill` werden fehlende Embeddings
/// nebenher nachgeholt. `profile` bestimmt die Löschfrist der Bereinigung.
///
/// # Errors
/// [`ServeError`], wenn Transport oder `close()` scheitern.
pub async fn serve_until_closed<S>(
    server: McpServer,
    stop: S,
    backfill: bool,
    profile: DeploymentProfile,
) -> Result<(), ServeError>
where
    S: std::future::Future<Output = ()>,
{
    let server = server.with_purge_deadline(PurgeDeadline::for_profile(profile));
    let reader = tokio::io::BufReader::new(tokio::io::stdin());
    serve_io_until_closed(server, reader, tokio::io::stdout(), stop, backfill).await
}

/// [`serve_until_closed`] über beliebige Ströme.
pub(crate) async fn serve_io_until_closed<R, W, S>(
    server: McpServer,
    reader: R,
    writer: W,
    stop: S,
    backfill: bool,
) -> Result<(), ServeError>
where
    R: tokio::io::AsyncBufRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
    S: std::future::Future<Output = ()>,
{
    let server = Arc::new(server);
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let mut purge_task = tokio::spawn(Arc::clone(&server).run_purge_schedule_until(stop_rx));
    let backfill_task = backfill.then(|| {
        let worker = Arc::clone(&server);
        tokio::spawn(async move {
            match worker.backfill_pending().await {
                Ok(0) => {}
                Ok(chunks) => tracing::info!(chunks, "pending-Embeddings nachgeholt"),
                Err(e) => tracing::warn!(error = %e, "Nachholen abgebrochen"),
            }
        })
    });

    let stdio_res = Arc::clone(&server).run_io_until(reader, writer, stop).await;

    // Hintergrundaufgaben immer vor `close()` beenden, damit alle `Arc`-Referenzen frei sind.
    let _ = stop_tx.send_replace(true);
    match tokio::time::timeout(PURGE_SHUTDOWN_TIMEOUT, &mut purge_task).await {
        Ok(Ok(())) => {}
        Ok(Err(join_err)) => {
            tracing::warn!(error = %join_err, "Bereinigungsaufgabe beim Beenden gescheitert");
        }
        Err(_elapsed) => {
            tracing::warn!(
                timeout_s = PURGE_SHUTDOWN_TIMEOUT.as_secs(),
                "Bereinigungsaufgabe beim Beenden zeitüberschritten, wird abgebrochen"
            );
            purge_task.abort();
            if let Err(join_err) = purge_task.await {
                if !join_err.is_cancelled() {
                    tracing::warn!(
                        error = %join_err,
                        "Bereinigungsaufgabe nach Abbruch gescheitert"
                    );
                }
            }
        }
    }
    if let Some(backfill_task) = backfill_task {
        backfill_task.abort();
        if let Err(join_err) = backfill_task.await {
            if !join_err.is_cancelled() {
                tracing::warn!(error = %join_err, "Nachholaufgabe nach Abbruch gescheitert");
            }
        }
    }

    match (stdio_res, close_server(server).await) {
        (Ok(()), Ok(())) => Ok(()),
        (Ok(()), Err(close_err)) => Err(ServeError::Close(close_err)),
        (Err(io_err), close_res) => {
            if let Err(close_err) = close_res {
                tracing::error!(
                    error = %close_err,
                    "Abschluss nach Transportfehler ebenfalls gescheitert"
                );
            }
            Err(ServeError::Transport(io_err.to_string()))
        }
    }
}

/// Schließt die Datenbank; verbliebene Referenzen sind ein Fehler, nie ein stilles Ende.
async fn close_server(server: Arc<McpServer>) -> Result<(), ContextraError> {
    let server = Arc::try_unwrap(server).map_err(|shared| {
        ContextraError::Internal(
            format!(
                "MCP-Server beim Beenden noch {}x referenziert; close() nicht möglich",
                Arc::strong_count(&shared)
            )
            .into(),
        )
    })?;
    let db = Arc::try_unwrap(server.into_db()).map_err(|shared| {
        ContextraError::Internal(
            format!(
                "Datenbank beim Beenden noch {}x referenziert; close() nicht möglich",
                Arc::strong_count(&shared)
            )
            .into(),
        )
    })?;
    db.close().await
}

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
        DiskCheck::NotPossible(NotCheckable::Unreadable) => "not_possible:unreadable",
        DiskCheck::NotPossible(NotCheckable::EarlierRun) => "not_possible:earlier_run",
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

/// Entfernter Inhalt besteht unter einem zweiten Dateinamen fort (`D-222` Nr. 6).
pub fn has_external_copy(exceptions: &[ErasureException]) -> bool {
    exceptions
        .iter()
        .any(|e| matches!(e, ErasureException::ExternalHardlink { .. }))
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
