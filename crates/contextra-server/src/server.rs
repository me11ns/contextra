//! # Modul: server
//!
//! **Zweck:** Start und geordnetes Ende: erst prüfen und binden, dann Stores öffnen, beim Ende
//! erst die Anfragen, dann den Fristtakt, zuletzt die Stores schließen.

use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use contextra::builder::DeploymentProfile;
use contextra::provider::{ProviderConfig, ProviderKind};
use contextra::{Clock, ContextraBuilder, ContextraError, SystemClock};
use tokio::net::TcpListener;
use tokio::sync::{watch, RwLock, Semaphore};
use tokio::task::JoinHandle;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::{self, ServerConfig};
use tokio_rustls::TlsAcceptor;

use crate::api::{router, App};
use crate::auth::Auth;
use crate::config::{
    Config, ConfigError, EmbeddingKind, OidcConfig, Profile, SourceConfig, StoreConfig, TlsConfig,
};
use crate::oidc::Oidc;
use crate::schedule::{self, Store, StoreState};
use crate::source::{self, Source};

/// Gründe, aus denen der Server nicht startet oder nicht sauber endet.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    /// Konfiguration abgelehnt.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// Zertifikat oder Schlüssel unbrauchbar.
    #[error("TLS: {0}")]
    Tls(String),
    /// Anmeldung nicht einzurichten.
    #[error("Anmeldung: {0}")]
    Auth(String),
    /// Adresse nicht belegbar.
    #[error("Adresse {addr} nicht belegbar: {source}")]
    Bind {
        /// Gewünschte Adresse.
        addr: SocketAddr,
        /// Ursache.
        source: std::io::Error,
    },
    /// Ein Store ließ sich nicht öffnen.
    #[error("Store \"{store}\" nicht zu öffnen: {source}")]
    Open {
        /// Name des Stores.
        store: String,
        /// Ursache.
        source: ContextraError,
    },
    /// Ein Store ließ sich nicht sauber schließen, etwa weil gelöschte Daten noch auf der
    /// Platte liegen (`L-4`).
    #[error("Store \"{store}\" nicht sauber geschlossen: {source}")]
    Close {
        /// Name des Stores.
        store: String,
        /// Ursache.
        source: ContextraError,
    },
    /// Eine Hintergrundaufgabe brach ab.
    #[error("Hintergrundaufgabe abgebrochen: {0}")]
    Task(String),
}

/// Laufender Server. Ohne [`Self::shutdown`] verworfen, stoppt er ohne Abschluss der Stores.
pub struct Server {
    local_addr: SocketAddr,
    stop: watch::Sender<bool>,
    net: JoinHandle<()>,
    schedule: JoinHandle<()>,
    sources: Vec<JoinHandle<()>>,
    /// Hält laufende Abgleiche zwischen zwei Dateien an.
    cancel: Arc<AtomicBool>,
    stores: Arc<Vec<Store>>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

/// Meldet auch bei einem Abbruch durch Panik, dass der Fristtakt nicht mehr läuft.
struct Alive(Arc<AtomicBool>);

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Server {
    /// Startet mit der Systemuhr. Braucht eine Tokio-Laufzeit mit mehreren Threads.
    ///
    /// # Errors
    /// [`ServerError`] mit dem Grund; dann lauscht nichts und kein Store bleibt offen.
    pub async fn start(config: Config) -> Result<Self, ServerError> {
        Self::start_with_clock(config, Arc::new(SystemClock::new())).await
    }

    /// Wie [`Self::start`] mit eigener Uhr für Stores, Suchfristen und Löschfristen.
    ///
    /// # Errors
    /// Wie [`Self::start`].
    pub async fn start_with_clock(
        config: Config,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ServerError> {
        config.validate()?;
        let tls = match &config.tls {
            Some(tls) => Some(acceptor(tls).await?),
            None => None,
        };
        let oidc = match &config.auth.oidc {
            Some(oidc) => Some(issuer(oidc, Arc::clone(&clock)).await?),
            None => None,
        };
        let bind_error = |source| ServerError::Bind {
            addr: config.listen,
            source,
        };
        // Vor den Stores: Eine belegte Adresse soll nichts öffnen. Angenommen wird erst später.
        let listener = TcpListener::bind(config.listen).await.map_err(bind_error)?;
        let local_addr = listener.local_addr().map_err(bind_error)?;

        let mut stores = Vec::with_capacity(config.stores.len());
        for store in &config.stores {
            match open(store, Arc::clone(&clock)).await {
                Ok(open) => stores.push(open),
                Err(e) => {
                    close(stores).await?;
                    return Err(e);
                }
            }
        }
        let stores = Arc::new(stores);

        let (stop, stopped) = watch::channel(false);
        let alive = Arc::new(AtomicBool::new(true));
        let takt = schedule::run(
            Arc::clone(&stores),
            Arc::clone(&clock),
            Duration::from_millis(config.purge_check_ms),
            stopped.clone(),
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let sources = stores
            .iter()
            .enumerate()
            .filter(|(_, store)| store.source.is_some())
            .map(|(index, _)| {
                let task = source::run(
                    Arc::clone(&stores),
                    index,
                    Arc::clone(&clock),
                    Arc::clone(&cancel),
                    stopped.clone(),
                );
                tokio::spawn(task)
            })
            .collect();
        let guard = Alive(Arc::clone(&alive));
        let schedule = tokio::spawn(async move {
            let _guard = guard;
            takt.await;
        });
        let app = Arc::new(App {
            stores: Arc::clone(&stores),
            access: config.access.clone(),
            allowed_origins: config.allowed_origins.clone(),
            auth: Auth::new(&config.auth, oidc, Arc::clone(&clock)),
            limits: config.limits.clone(),
            clock,
            searches: Arc::new(Semaphore::new(config.limits.max_concurrent_requests)),
            scans: Arc::new(Semaphore::new(config.limits.max_concurrent_requests)),
            schedule_alive: alive,
        });
        let net = tokio::spawn(crate::net::serve(
            listener,
            tls,
            router(app),
            config.limits.clone(),
            stopped,
        ));
        Ok(Self {
            local_addr,
            stop,
            net,
            schedule,
            sources,
            cancel,
            stores,
        })
    }

    /// Tatsächliche Lausch-Adresse (bei Port 0 der vergebene).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Geordnetes Ende: nichts mehr annehmen, laufende Anfragen beantworten, begonnenen
    /// Fristlauf beenden, Abgleiche anhalten, Stores schließen. Erst nach `Ok` ist alles
    /// dauerhaft.
    ///
    /// # Errors
    /// [`ServerError::Close`] oder [`ServerError::Task`].
    pub async fn shutdown(self) -> Result<(), ServerError> {
        self.cancel.store(true, Ordering::Release);
        self.stop.send_replace(true);
        self.net
            .await
            .map_err(|e| ServerError::Task(e.to_string()))?;
        self.schedule
            .await
            .map_err(|e| ServerError::Task(e.to_string()))?;
        for source in self.sources {
            source.await.map_err(|e| ServerError::Task(e.to_string()))?;
        }
        let stores = Arc::try_unwrap(self.stores)
            .map_err(|_| ServerError::Task("Stores sind noch in Benutzung".into()))?;
        close(stores).await
    }
}

/// Hinterlegt die Bestätigung des Betreibers für die wartenden Löschungen eines Stores; der
/// nächste Abgleich wertet sie aus. Blockiert.
///
/// # Errors
/// [`ConfigError`] bei unbekanntem Store, Store ohne Quelle, ungültiger Kennung oder wenn die
/// Datei nicht zu schreiben ist.
pub fn confirm_removals(config: &Config, store: &str, token: &str) -> Result<(), ConfigError> {
    let invalid = |why: &str| ConfigError::Invalid(why.into());
    let source = config
        .stores
        .iter()
        .find(|s| s.name == store)
        .and_then(|s| s.source.as_ref())
        .ok_or_else(|| invalid("Store unbekannt oder ohne source"))?;
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid(
            "die Kennung hat 64 Hex-Zeichen (Zustand: pending.token)",
        ));
    }
    let path = source::confirmation_file(&source.state_file);
    contextra::replace_file_durably(&path, token.as_bytes())
        .map_err(|source| ConfigError::Read { path, source })
}

/// Schließt alle Stores, auch wenn einer scheitert; meldet den ersten Fehler.
async fn close(stores: Vec<Store>) -> Result<(), ServerError> {
    let mut first = Ok(());
    for store in stores {
        let result = match Arc::try_unwrap(store.db) {
            Ok(db) => db.close().await.map_err(|source| ServerError::Close {
                store: store.name.clone(),
                source,
            }),
            Err(_) => Err(ServerError::Task(format!(
                "Store \"{}\" ist noch in Benutzung",
                store.name
            ))),
        };
        if let Err(e) = &result {
            tracing::error!(error = %e, "Abschluss gescheitert");
        }
        first = first.and(result);
    }
    first
}

async fn open(config: &StoreConfig, clock: Arc<dyn Clock>) -> Result<Store, ServerError> {
    let invalid = |why: String| ServerError::Config(ConfigError::Invalid(why));
    // Ein vertippter Pfad ergäbe sonst einen leeren Store, der „keine Treffer“ meldet.
    let is_dir = tokio::fs::metadata(&config.data_dir)
        .await
        .is_ok_and(|m| m.is_dir());
    if !is_dir {
        return Err(invalid(format!(
            "data_dir {} ist kein vorhandenes Verzeichnis",
            config.data_dir.display()
        )));
    }
    let profile = match config.profile {
        Profile::Standard => DeploymentProfile::Standard,
        Profile::Regulated => DeploymentProfile::Regulated,
    };
    let mut builder = ContextraBuilder::new(&config.data_dir)
        .with_profile(profile)
        .with_clock(clock)
        .require_deletion_list();
    if let Some(path) = &config.deletion_list {
        builder = builder.with_deletion_list(path);
    }
    if let Some(path) = &config.passphrase_file {
        let text = tokio::fs::read_to_string(path).await.map_err(|source| {
            ServerError::Config(ConfigError::Read {
                path: path.clone(),
                source,
            })
        })?;
        builder = builder.with_encryption_passphrase(text.trim_end_matches(['\r', '\n']));
    }
    if let Some(embedding) = &config.embedding {
        let mut provider = ProviderConfig::new(match embedding.kind {
            EmbeddingKind::Ollama => ProviderKind::Ollama,
            EmbeddingKind::Openai => ProviderKind::OpenAi,
        });
        provider.base_url.clone_from(&embedding.base_url);
        provider.model.clone_from(&embedding.model);
        builder = builder.with_provider(provider);
    }
    let source = match &config.source {
        Some(source) => Some(prepare_source(source.clone(), &config.data_dir).await?),
        None => None,
    };
    let db = builder.build().await.map_err(|source| ServerError::Open {
        store: config.name.clone(),
        source,
    })?;
    Ok(Store {
        name: config.name.clone(),
        db: Arc::new(db),
        profile,
        state: RwLock::new(StoreState::default()),
        source,
    })
}

/// Prüft die Orte der Quelle mit aufgelösten Verweisen und lädt ihren Stand. Die Freigabe
/// selbst darf fehlen: Der Server startet auch, wenn sie gerade ausgefallen ist.
async fn prepare_source(config: SourceConfig, data_dir: &Path) -> Result<Source, ServerError> {
    let invalid = |why: &str| ServerError::Config(ConfigError::Invalid(format!("source: {why}")));
    let resolved = |path: PathBuf| async move {
        match tokio::fs::canonicalize(&path).await {
            Ok(found) => Ok(found),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(path),
            Err(source) => Err(ServerError::Config(ConfigError::Read { path, source })),
        }
    };
    let parent = |file: &Path| match file.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from("."),
    };
    // Eine ausgefallene Einhängung darf den Start nicht verhindern.
    let root = match tokio::fs::canonicalize(&config.root).await {
        Ok(found) => found,
        Err(_) => config.root.clone(),
    };
    let data_dir = resolved(data_dir.to_path_buf()).await?;
    let state_dir = tokio::fs::canonicalize(parent(&config.state_file))
        .await
        .map_err(|_| invalid("Verzeichnis von state_file fehlt"))?;
    let rights = resolved(config.rights_file.clone()).await?;
    if root.starts_with(&data_dir)
        || data_dir.starts_with(&root)
        || [&state_dir, &rights]
            .iter()
            .any(|p| p.starts_with(&root) || p.starts_with(&data_dir))
    {
        return Err(invalid(
            "Freigabe, data_dir, rights_file und state_file überschneiden sich",
        ));
    }
    tokio::task::spawn_blocking(move || Source::open(config))
        .await
        .map_err(|e| ServerError::Task(e.to_string()))
}

async fn issuer(config: &OidcConfig, clock: Arc<dyn Clock>) -> Result<Oidc, ServerError> {
    let ca = match &config.ca_file {
        Some(path) => Some(tokio::fs::read(path).await.map_err(|source| {
            ServerError::Config(ConfigError::Read {
                path: path.clone(),
                source,
            })
        })?),
        None => None,
    };
    Oidc::new(config, ca.as_deref(), clock).map_err(ServerError::Auth)
}

async fn acceptor(config: &TlsConfig) -> Result<TlsAcceptor, ServerError> {
    let read = |path: PathBuf| async move {
        tokio::fs::read(&path)
            .await
            .map_err(|source| ServerError::Config(ConfigError::Read { path, source }))
    };
    let cert = read(config.cert.clone()).await?;
    let key = read(config.key.clone()).await?;
    let tls = |e: &dyn std::fmt::Display| ServerError::Tls(e.to_string());
    let chain = CertificateDer::pem_slice_iter(&cert)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| tls(&e))?;
    if chain.is_empty() {
        return Err(ServerError::Tls("keine Zertifikate in der Datei".into()));
    }
    let key = PrivateKeyDer::from_pem_slice(&key).map_err(|e| tls(&e))?;
    #[expect(
        deprecated,
        reason = "`ring` ohne Post-Quanten-Verfahren; `aws-lc-rs` brächte C-Bau und Lizenzausnahmen"
    )]
    let provider = rustls::crypto::ring::default_provider();
    let mut server = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| tls(&e))?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(|e| tls(&e))?;
    server.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(server)))
}
