//! `contextra mcp`: Provider-Konfiguration auflösen und Stdio-Server starten.
//!
//! Die Provider-Fabrik (`D-48`, `D-138`) ruft die Fassade auf; die CLI liefert nur die
//! Konfiguration aus Argumenten und Umgebung (I-FAS-1, keine Kante zu `infer-http`).

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::config;
use crate::error::CliError;
use crate::McpArgs;

use contextra::ProviderStatus;
use contextra_mcp::runtime_helpers::{self, ServeError};
use contextra_mcp::{McpServer, NoEmbedder};

/// `SIGTERM` und `SIGINT` beenden den Server wie EOF: mit `close()`.
fn shutdown_signal() -> Result<impl std::future::Future<Output = ()>, CliError> {
    runtime_helpers::shutdown_signal().map_err(|e| {
        CliError::internal(
            format!("Signalbehandlung nicht einrichtbar: {e}"),
            "Ressourcen prüfen".into(),
        )
    })
}

/// Startet den Server und blockiert bis zum Ende von stdin oder einem Abbruchsignal.
///
/// # Errors
/// Bei ungültiger Provider-Konfiguration oder wenn Datenbank bzw. Transport scheitern.
pub async fn serve(
    data_dir: &std::path::Path,
    args: McpArgs,
    env: BTreeMap<String, String>,
) -> Result<(), CliError> {
    let profile = config::resolve_profile(args.profile.as_deref(), &env)?;
    let provider = config::resolve_provider(&args.embed, &env)?;
    // Die Dimension bindet jede Collection beim Anlegen selbst (`D-141`). Ein Abgleich
    // gegen bereits gebundene Fingerprints beim Start fehlt, bis die Engine ihn
    // offenlegt (`FA-02`).
    let labels = runtime_helpers::acl_labels(&env);
    let db = runtime_helpers::open_store(data_dir, &env, profile, |builder| {
        builder.with_provider(provider).with_acl_labels(labels)
    })
    .await
    .map_err(|e| CliError::from_contextra(&e))?;
    let ready = match db.provider() {
        ProviderStatus::Ready {
            embedder,
            fingerprint,
            ..
        } => Some((Arc::clone(embedder), fingerprint.clone())),
        ProviderStatus::Unreachable(why) => {
            tracing::warn!(error = %why, "Embedder nicht erreichbar, Start im degradierten Modus");
            None
        }
        ProviderStatus::Disabled => None,
    };
    let db = Arc::new(db);
    let allow_erase = args.allow_write && args.allow_erase;
    if args.allow_erase && !args.allow_write {
        tracing::warn!("--allow-erase ohne --allow-write ignoriert; Löschwerkzeuge bleiben aus");
    }
    let server = match ready {
        Some((embedder, fingerprint)) => {
            McpServer::with_write_permission(db, embedder, args.allow_write)
                .map_err(|e| CliError::from_contextra(&e))?
                .with_embedding_fingerprint(fingerprint)
                .with_erase_enabled(allow_erase)
        }
        None => McpServer::with_write_permission(db, NoEmbedder::shared(), args.allow_write)
            .map_err(|e| CliError::from_contextra(&e))?
            .with_erase_enabled(allow_erase),
    };
    // Vor den Hintergrundaufgaben: Ein Fehlschlag bricht den Start ab.
    let shutdown = shutdown_signal()?;
    runtime_helpers::serve_until_closed(server, shutdown, args.allow_write, profile)
        .await
        .map_err(|e| match e {
            ServeError::Close(close_err) => crate::commands::close_failure(&close_err),
            ServeError::Transport(io_err) => CliError::internal(
                format!("Transport abgebrochen: {io_err}"),
                "Pipe und Prozess prüfen; das Protokoll läuft über stdin/stdout".into(),
            ),
        })
}
