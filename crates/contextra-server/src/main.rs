//! Binary `contextra-server <konfiguration.toml>`. Ende mit SIGTERM oder SIGINT.
//! `contextra-server schluessel` erzeugt einen Zugriffsschlüssel und den Hash für die
//! Konfiguration. `contextra-server bestaetigen <konfiguration.toml> <store> <kennung>` gibt
//! wartende Löschungen eines Abgleichs frei (`B-1204`).
//!
//! Exit-Codes: 0 sauber beendet, 1 Start oder Abschluss gescheitert, 2 Aufruf oder
//! Konfiguration falsch.

#![forbid(unsafe_code)]

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use contextra_server::{confirm_removals, generate_access_key, Config, Server, ServerError};

const USAGE: &str = "Aufruf: contextra-server <konfiguration.toml> | schluessel | \
                     bestaetigen <konfiguration.toml> <store> <kennung>";

fn main() -> ExitCode {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "bestaetigen") {
        return confirm(&args.split_off(1));
    }
    let (Some(path), true) = (args.pop().map(PathBuf::from), args.is_empty()) else {
        return fail(2, USAGE);
    };
    if path.as_os_str() == "schluessel" {
        return new_key();
    }
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    let config = match Config::load(&path) {
        Ok(config) => config,
        Err(e) => return fail(2, &e.to_string()),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => return fail(1, &e.to_string()),
    };
    match runtime.block_on(run(config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e @ ServerError::Config(_)) => fail(2, &e.to_string()),
        Err(e) => fail(1, &e.to_string()),
    }
}

fn confirm(args: &[std::ffi::OsString]) -> ExitCode {
    let [config, store, token] = args else {
        return fail(2, USAGE);
    };
    let (Some(store), Some(token)) = (store.to_str(), token.to_str()) else {
        return fail(2, USAGE);
    };
    let config = match Config::load(&PathBuf::from(config)) {
        Ok(config) => config,
        Err(e) => return fail(2, &e.to_string()),
    };
    match confirm_removals(&config, store, token) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(1, &e.to_string()),
    }
}

/// Die einzige Stelle, an der ein Schlüssel je erscheint.
fn new_key() -> ExitCode {
    let Some((key, hash)) = generate_access_key() else {
        return fail(1, "kein Zufall vom System");
    };
    match writeln!(std::io::stdout(), "Schlüssel: {key}\nsha256 = \"{hash}\"") {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(1, &e.to_string()),
    }
}

fn fail(code: u8, why: &str) -> ExitCode {
    // Ist stderr geschlossen, bleibt der Exit-Code.
    let _written = writeln!(std::io::stderr(), "contextra-server: {why}");
    ExitCode::from(code)
}

async fn run(config: Config) -> Result<(), ServerError> {
    // Vor dem Start: Ein Signal während des Öffnens beendet danach geordnet.
    let signals = Signals::install().map_err(|e| ServerError::Task(e.to_string()))?;
    let server = Server::start(config).await?;
    writeln!(
        std::io::stdout(),
        "contextra-server lauscht auf {}",
        server.local_addr()
    )
    .map_err(|e| ServerError::Task(e.to_string()))?;
    signals.wait().await;
    tracing::info!("Ende angefordert");
    server.shutdown().await
}

#[cfg(unix)]
struct Signals {
    term: tokio::signal::unix::Signal,
    int: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Signals {
    fn install() -> std::io::Result<Self> {
        use tokio::signal::unix::{signal, SignalKind};
        Ok(Self {
            term: signal(SignalKind::terminate())?,
            int: signal(SignalKind::interrupt())?,
        })
    }

    async fn wait(mut self) {
        tokio::select! {
            _ = self.term.recv() => {}
            _ = self.int.recv() => {}
        }
    }
}

#[cfg(not(unix))]
struct Signals;

#[cfg(not(unix))]
impl Signals {
    fn install() -> std::io::Result<Self> {
        Ok(Self)
    }

    async fn wait(self) {
        if let Err(e) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %e, "Strg+C nicht abfangbar; Server endet");
        }
    }
}
