//! # Modul: config
//!
//! **Zweck:** Konfigurationsdatei (TOML). Unbekannte Schlüssel sind ein Fehler, damit ein
//! Tippfehler nie still eine Grenze oder eine Zugriffsregel abschaltet.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

/// Fehler in der Konfiguration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// Datei nicht lesbar.
    #[error("Datei {path} nicht lesbar: {source}")]
    Read {
        /// Betroffene Datei.
        path: PathBuf,
        /// Ursache.
        source: std::io::Error,
    },
    /// Kein gültiges TOML oder unbekannter Schlüssel.
    #[error("Konfiguration ungültig: {0}")]
    Parse(#[from] toml::de::Error),
    /// Werte verstoßen gegen eine Regel.
    #[error("Konfiguration abgelehnt: {0}")]
    Invalid(String),
}

/// Vollständige Server-Konfiguration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Lausch-Adresse (`IP:Port`, kein Rechnername).
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    /// TLS; ohne Abschnitt nur Klartext auf Loopback.
    pub tls: Option<TlsConfig>,
    /// Grenzen je Anfrage (`B-45f`).
    #[serde(default)]
    pub limits: Limits,
    /// Freigaben unabhängig von Gruppen und Schlüsseln.
    #[serde(default)]
    pub access: Access,
    /// Herkünfte (`Origin`), von denen Browser anfragen dürfen, wörtlich wie
    /// `https://chat.example.org`. Vorgabe: keine (DNS-Rebinding). Programme schicken keinen
    /// `Origin` und brauchen keinen Eintrag.
    #[serde(default)]
    pub allowed_origins: BTreeSet<String>,
    /// Anmeldung (`D-243` Nr. 3). Ohne einen Weg darin startet der Server nicht.
    #[serde(default)]
    pub auth: AuthConfig,
    /// Abstand der Prüfung auf fällige Löschfristen; nie länger als die halbe Frist.
    #[serde(default = "default_purge_check_ms")]
    pub purge_check_ms: u64,
    /// Die Stores, deren einziger Besitzer der Server ist.
    #[serde(rename = "store", default)]
    pub stores: Vec<StoreConfig>,
}

/// Zertifikat und Schlüssel im PEM-Format.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    /// Zertifikatskette.
    pub cert: PathBuf,
    /// Privater Schlüssel.
    pub key: PathBuf,
}

/// Grenzen; alle müssen größer als null sein.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Limits {
    /// Größter Anfragekörper.
    pub max_body_bytes: usize,
    /// Zeit je Anfrage einschließlich Empfang des Körpers.
    pub request_timeout_ms: u64,
    /// Gleichzeitige Suchen; darüber hinaus sofort `503`, keine Warteschlange.
    pub max_concurrent_requests: usize,
    /// Gleichzeitig offene Verbindungen.
    pub max_connections: usize,
    /// Größte Länge des Suchtexts.
    pub max_query_bytes: usize,
    /// Größtes `k`, zugleich die größte Seite beim Auflisten.
    pub max_results: usize,
    /// Größtes Token-Budget eines Kontexts.
    pub max_context_tokens: usize,
    /// Größte Antwort eines Lesevorgangs; darüber wird abgewiesen, nicht gekürzt.
    pub max_response_bytes: usize,
    /// Zeit, die laufende Anfragen beim Beenden noch bekommen.
    pub shutdown_grace_ms: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_body_bytes: 64 * 1024,
            request_timeout_ms: 10_000,
            max_concurrent_requests: 32,
            max_connections: 256,
            max_query_bytes: 4096,
            max_results: 50,
            max_context_tokens: 16 * 1024,
            max_response_bytes: 1024 * 1024,
            shutdown_grace_ms: 30_000,
        }
    }
}

impl Limits {
    pub(crate) fn request_timeout(&self) -> Duration {
        Duration::from_millis(self.request_timeout_ms)
    }

    pub(crate) fn shutdown_grace(&self) -> Duration {
        Duration::from_millis(self.shutdown_grace_ms)
    }
}

/// Was für alle mit Leserecht freigegeben ist (`D-243` Nr. 3).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Access {
    /// Ohne Anmeldung auch Dokumente ohne Label zeigen. Vorgabe: nein. Verlangt
    /// `auth.anonymous_loopback`; Angemeldeten zeigt Unbeschriftetes nur die Rolle Verwaltung.
    pub unlabeled_visible: bool,
    /// Labels, deren Dokumente für alle freigegeben sind.
    pub public_labels: BTreeSet<String>,
}

/// Wege der Anmeldung. Kennwörter gibt es nicht.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AuthConfig {
    /// Anfragen ohne Anmeldung zulassen; nur auf einer Loopback-Adresse.
    pub anonymous_loopback: bool,
    /// Menschen: Bearer-JWT eines OIDC-Ausstellers.
    pub oidc: Option<OidcConfig>,
    /// Gruppen aus dem Token und ihre Rechte.
    #[serde(rename = "group")]
    pub groups: Vec<GroupConfig>,
    /// Programme: Zugriffsschlüssel.
    #[serde(rename = "key")]
    pub keys: Vec<KeyConfig>,
}

/// OIDC-Aussteller (Entra ID, Keycloak).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcConfig {
    /// Aussteller, genau wie im Claim `iss`; `https`, `http` nur auf Loopback.
    pub issuer: String,
    /// Erwarteter Claim `aud`.
    pub audience: String,
    /// Claim mit der Liste der Gruppen.
    #[serde(default = "default_groups_claim")]
    pub groups_claim: String,
    /// Zugelassene Signaturverfahren; nur asymmetrische sind angebbar.
    #[serde(default = "default_algorithms")]
    pub algorithms: Vec<SignatureAlgorithm>,
    /// Zusätzliches Wurzelzertifikat (PEM) für einen Aussteller mit eigener CA.
    pub ca_file: Option<PathBuf>,
    /// Frist je Abruf.
    #[serde(default = "default_fetch_timeout_ms")]
    pub fetch_timeout_ms: u64,
    /// Größte Antwort je Abruf.
    #[serde(default = "default_fetch_max_bytes")]
    pub fetch_max_bytes: usize,
    /// Toleranz für `exp` und `nbf`.
    #[serde(default = "default_leeway_s")]
    pub leeway_s: u64,
    /// Ab diesem Alter werden die Schlüssel neu geholt.
    #[serde(default = "default_keys_refresh_s")]
    pub keys_refresh_s: u64,
    /// Ist der Aussteller nicht erreichbar, gelten bekannte Schlüssel höchstens so lange.
    #[serde(default = "default_keys_expire_s")]
    pub keys_expire_s: u64,
    /// Mindestabstand zweier Abrufe, auch bei unbekannter Schlüsselkennung.
    #[serde(default = "default_keys_min_interval_s")]
    pub keys_min_interval_s: u64,
}

/// Signaturverfahren. `none` und symmetrische Verfahren sind nicht darstellbar.
#[allow(missing_docs, clippy::upper_case_acronyms)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum SignatureAlgorithm {
    RS256,
    RS384,
    RS512,
    PS256,
    PS384,
    PS512,
    ES256,
    ES384,
}

/// Die vier Rollen (`D-243` Nr. 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Suchen.
    Lesen,
    /// Quellen und Dokumente pflegen (noch ohne Oberfläche).
    Pflegen,
    /// Personensuche, Löschen, Hold, Protokoll (noch ohne Oberfläche).
    Datenschutz,
    /// Zustand samt Zählern; sieht auch Dokumente ohne Label.
    Verwaltung,
}

/// Rechte einer Gruppe.
#[derive(Debug, Clone, Deserialize)]
pub struct GroupConfig {
    /// Wert im Gruppen-Claim; `*` gilt für jede angemeldete Person.
    pub name: String,
    /// Rechte.
    #[serde(flatten)]
    pub grant: Grant,
}

/// Ein Zugriffsschlüssel. Erzeugen mit `contextra-server schluessel`.
#[derive(Debug, Clone, Deserialize)]
pub struct KeyConfig {
    /// Name für die Verwaltung.
    pub name: String,
    /// SHA-256 des Schlüssels, hexadezimal. Der Schlüssel selbst steht nirgends.
    pub sha256: String,
    /// Ablauf in Unix-Sekunden.
    pub expires_unix_s: Option<u64>,
    /// Rechte.
    #[serde(flatten)]
    pub grant: Grant,
}

/// Rollen und ihr Bereich. `serde` kann bei `flatten` keine unbekannten Schlüssel ablehnen;
/// deshalb prüft [`Config::load`] sie selbst.
#[derive(Debug, Clone, Deserialize)]
pub struct Grant {
    /// Rollen.
    pub roles: BTreeSet<Role>,
    /// Labels, deren Dokumente sichtbar sind.
    #[serde(default)]
    pub labels: BTreeSet<String>,
    /// Stores, für die das gilt.
    pub stores: BTreeSet<String>,
    /// Einschränkung auf Collections; leer: alle dieser Stores.
    #[serde(default)]
    pub collections: BTreeSet<String>,
}

/// Ein Store.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreConfig {
    /// Name in der Schnittstelle (`a-z`, `0-9`, `-`, `_`).
    pub name: String,
    /// Datenverzeichnis; muss vorhanden sein.
    pub data_dir: PathBuf,
    /// Betriebsprofil, bestimmt auch die Löschfrist.
    #[serde(default)]
    pub profile: Profile,
    /// Löschliste außerhalb des `data_dir` (`D-193`). Ohne Angabe gilt die, an die der Bestand
    /// schon gebunden ist; ohne Liste startet der Server nicht.
    pub deletion_list: Option<PathBuf>,
    /// Datei mit der Passphrase eines verschlüsselten Stores.
    pub passphrase_file: Option<PathBuf>,
    /// Embedding-Provider auf Loopback; ohne Abschnitt nur Volltextsuche.
    pub embedding: Option<EmbeddingConfig>,
    /// Dateifreigabe, die der Server regelmäßig abgleicht (`B-1204`).
    pub source: Option<SourceConfig>,
}

/// Eingehängte Dateifreigabe eines Stores. Alle Dateien außer `root` liegen außerhalb der
/// Freigabe: Wer dort schreiben darf, gäbe sich sonst selbst Rechte.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceConfig {
    /// Wurzel der Freigabe; trägt die Datei `.contextra-quelle`.
    pub root: PathBuf,
    /// Zuordnung Pfad → Labels (`[[regel]]` mit `pfad` und `labels`).
    pub rights_file: PathBuf,
    /// Dauerhafter Stand des Abgleichs.
    pub state_file: PathBuf,
    /// Collection, in die eingelesen wird.
    pub collection: String,
    /// Pause zwischen zwei Läufen.
    #[serde(default = "default_interval_ms")]
    pub interval_ms: u64,
    /// Mehr Löschungen je Lauf verlangen eine Bestätigung.
    #[serde(default = "default_max_removals")]
    pub max_removals: usize,
    /// Ab sechs Löschungen verlangt auch ein größerer Anteil des Bestands eine Bestätigung.
    #[serde(default = "default_max_removal_percent")]
    pub max_removal_percent: u8,
}

fn default_interval_ms() -> u64 {
    900_000
}

fn default_max_removals() -> usize {
    20
}

fn default_max_removal_percent() -> u8 {
    20
}

/// Betriebsprofil (`SPEC §5.6`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    /// Löschfrist 7 Tage.
    #[default]
    Standard,
    /// Löschfrist 24 Stunden.
    Regulated,
}

/// Embedding-Provider.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingConfig {
    /// `ollama` oder `openai`.
    pub kind: EmbeddingKind,
    /// Basis-URL.
    pub base_url: Option<String>,
    /// Modell.
    pub model: Option<String>,
}

/// Dialekt des Providers.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EmbeddingKind {
    /// Ollama.
    Ollama,
    /// OpenAI-kompatibel.
    Openai,
}

fn default_groups_claim() -> String {
    "groups".into()
}

fn default_algorithms() -> Vec<SignatureAlgorithm> {
    vec![SignatureAlgorithm::RS256]
}

fn default_fetch_timeout_ms() -> u64 {
    4_000
}

fn default_fetch_max_bytes() -> usize {
    256 * 1024
}

fn default_leeway_s() -> u64 {
    30
}

fn default_keys_refresh_s() -> u64 {
    3_600
}

fn default_keys_expire_s() -> u64 {
    86_400
}

fn default_keys_min_interval_s() -> u64 {
    30
}

fn default_listen() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 8480))
}

fn default_purge_check_ms() -> u64 {
    60_000
}

impl Config {
    /// Liest und prüft die Datei; relative Pfade gelten ab ihrem Verzeichnis.
    ///
    /// Blockiert; vor dem Start des Servers aufrufen.
    ///
    /// # Errors
    /// [`ConfigError`] mit dem Grund der Ablehnung.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let mut config: Self = toml::from_str(&text)?;
        check_grant_keys(&text)?;
        if let Some(base) = path.parent() {
            config.resolve_paths(base);
        }
        config.validate()?;
        Ok(config)
    }

    fn resolve_paths(&mut self, base: &Path) {
        let resolve = |p: &mut PathBuf| {
            if p.is_relative() {
                *p = base.join(&*p);
            }
        };
        if let Some(tls) = &mut self.tls {
            resolve(&mut tls.cert);
            resolve(&mut tls.key);
        }
        if let Some(file) = self.auth.oidc.as_mut().and_then(|o| o.ca_file.as_mut()) {
            resolve(file);
        }
        for store in &mut self.stores {
            resolve(&mut store.data_dir);
            if let Some(file) = &mut store.deletion_list {
                resolve(file);
            }
            if let Some(file) = &mut store.passphrase_file {
                resolve(file);
            }
            if let Some(source) = &mut store.source {
                resolve(&mut source.root);
                resolve(&mut source.rights_file);
                resolve(&mut source.state_file);
            }
        }
    }

    /// Prüft die Regeln; [`Server::start`](crate::Server::start) ruft das selbst auf.
    ///
    /// # Errors
    /// [`ConfigError::Invalid`] mit dem Grund.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let invalid = |why: String| Err(ConfigError::Invalid(why));
        if !self.listen.ip().is_loopback() {
            if self.auth.anonymous_loopback {
                return invalid(format!(
                    "auth.anonymous_loopback gilt nur auf Loopback, nicht auf \"{}\"",
                    self.listen
                ));
            }
            if self.tls.is_none() {
                return invalid(format!(
                    "listen = \"{}\" ist keine Loopback-Adresse und verlangt [tls]",
                    self.listen
                ));
            }
        }
        let l = &self.limits;
        if l.max_body_bytes == 0
            || l.request_timeout_ms == 0
            || l.max_concurrent_requests == 0
            || l.max_connections == 0
            || l.max_query_bytes == 0
            || l.max_results == 0
            || l.max_context_tokens == 0
            || l.max_response_bytes == 0
            || self.purge_check_ms == 0
        {
            return invalid("alle Grenzen und purge_check_ms müssen größer als 0 sein".into());
        }
        if l.max_concurrent_requests > 10_000 || l.max_connections > 100_000 {
            return invalid("max_concurrent_requests oder max_connections zu groß".into());
        }
        if self
            .allowed_origins
            .iter()
            .any(|o| !(o.starts_with("https://") || o.starts_with("http://")))
        {
            return invalid("allowed_origins: nur volle Herkünfte mit http(s)://".into());
        }
        if self
            .access
            .public_labels
            .iter()
            .any(|label| label.trim().is_empty() || label == contextra::BLOCKED_LABEL)
        {
            return invalid("public_labels enthält ein leeres oder reserviertes Label".into());
        }
        if self.stores.is_empty() {
            return invalid("mindestens ein [[store]] ist nötig".into());
        }
        let mut names = BTreeSet::new();
        for store in &self.stores {
            if store.name.is_empty()
                || !store
                    .name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_".contains(c))
            {
                return invalid(format!("Store-Name \"{}\" ist nicht erlaubt", store.name));
            }
            if !names.insert(store.name.as_str()) {
                return invalid(format!("Store-Name \"{}\" doppelt", store.name));
            }
            if let Some(source) = &store.source {
                source.validate(&store.name, &store.data_dir)?;
            }
        }
        self.validate_auth(&names)
    }

    fn validate_auth(&self, stores: &BTreeSet<&str>) -> Result<(), ConfigError> {
        let invalid = |why: String| Err(ConfigError::Invalid(why));
        let auth = &self.auth;
        if !auth.anonymous_loopback && auth.oidc.is_none() && auth.keys.is_empty() {
            return invalid(
                "keine Anmeldung eingerichtet: [auth.oidc] oder [[auth.key]] angeben, oder \
                 ausdrücklich auth.anonymous_loopback = true (B-1201)"
                    .into(),
            );
        }
        if self.access.unlabeled_visible && !auth.anonymous_loopback {
            return invalid("access.unlabeled_visible verlangt auth.anonymous_loopback".into());
        }
        if auth.oidc.is_none() && !auth.groups.is_empty() {
            return invalid("[[auth.group]] verlangt [auth.oidc]".into());
        }
        if let Some(oidc) = &auth.oidc {
            if crate::oidc::issuer_url(&oidc.issuer).is_none() {
                return invalid(
                    "auth.oidc.issuer muss eine https-Adresse sein (http nur auf Loopback)".into(),
                );
            }
            if oidc.audience.is_empty()
                || oidc.groups_claim.is_empty()
                || oidc.algorithms.is_empty()
            {
                return invalid("auth.oidc: audience, groups_claim und algorithms angeben".into());
            }
            if oidc.fetch_timeout_ms == 0
                || oidc.fetch_max_bytes == 0
                || oidc.keys_refresh_s == 0
                || oidc.keys_expire_s < oidc.keys_refresh_s
                || oidc.leeway_s > 300
            {
                return invalid(
                    "auth.oidc: Grenzen größer als 0, keys_expire_s nicht kleiner als \
                     keys_refresh_s, leeway_s höchstens 300"
                        .into(),
                );
            }
        }
        let grant = |what: &str, g: &Grant| {
            if g.roles.is_empty() || g.stores.is_empty() {
                return invalid(format!("{what}: roles und stores angeben"));
            }
            if let Some(store) = g.stores.iter().find(|s| !stores.contains(s.as_str())) {
                return invalid(format!("{what}: Store \"{store}\" gibt es nicht"));
            }
            if g.labels.iter().any(|l| l.trim().is_empty()) {
                return invalid(format!("{what}: leeres Label"));
            }
            if g.labels.contains(contextra::BLOCKED_LABEL) {
                return invalid(format!("{what}: reserviertes Label"));
            }
            Ok(())
        };
        let mut groups = BTreeSet::new();
        for group in &auth.groups {
            if group.name.is_empty() || !groups.insert(group.name.as_str()) {
                return invalid(format!("Gruppe \"{}\" leer oder doppelt", group.name));
            }
            grant(&format!("Gruppe \"{}\"", group.name), &group.grant)?;
        }
        let (mut names, mut hashes) = (BTreeSet::new(), BTreeSet::new());
        for key in &auth.keys {
            if key.name.is_empty() || !names.insert(key.name.as_str()) {
                return invalid(format!("Schlüssel \"{}\" leer oder doppelt", key.name));
            }
            let Some(hash) = crate::auth::parse_hash(&key.sha256) else {
                return invalid(format!(
                    "Schlüssel \"{}\": sha256 hat keine 64 Hex-Zeichen",
                    key.name
                ));
            };
            if !hashes.insert(hash) {
                return invalid(format!("Schlüssel \"{}\": sha256 doppelt", key.name));
            }
            grant(&format!("Schlüssel \"{}\"", key.name), &key.grant)?;
        }
        Ok(())
    }
}

impl SourceConfig {
    /// Lexikalisch; der Start prüft zusätzlich die aufgelösten Pfade.
    fn validate(&self, store: &str, data_dir: &Path) -> Result<(), ConfigError> {
        let invalid = |why: &str| {
            Err(ConfigError::Invalid(format!(
                "Store \"{store}\", source: {why}"
            )))
        };
        if self.interval_ms == 0 || self.max_removal_percent > 100 {
            return invalid("interval_ms größer als 0, max_removal_percent höchstens 100");
        }
        if self.collection.trim().is_empty() {
            return invalid("collection angeben");
        }
        if self.root.starts_with(data_dir) || data_dir.starts_with(&self.root) {
            return invalid("root und data_dir dürfen einander nicht enthalten");
        }
        for file in [&self.rights_file, &self.state_file] {
            if file.starts_with(&self.root) || file.starts_with(data_dir) {
                return invalid(
                    "rights_file und state_file liegen außerhalb von root und data_dir",
                );
            }
        }
        Ok(())
    }
}

/// Unbekannte Schlüssel in `[[auth.group]]` und `[[auth.key]]`: Ein vertippter `collections`
/// gäbe sonst still alle Collections frei.
fn check_grant_keys(text: &str) -> Result<(), ConfigError> {
    const GRANT: [&str; 4] = ["roles", "labels", "stores", "collections"];
    let table: toml::Table = toml::from_str(text)?;
    for (kind, own) in [
        ("group", &["name"][..]),
        ("key", &["name", "sha256", "expires_unix_s"][..]),
    ] {
        let entries = table
            .get("auth")
            .and_then(|auth| auth.get(kind))
            .and_then(toml::Value::as_array);
        for entry in entries.into_iter().flatten() {
            let unknown = entry.as_table().and_then(|t| {
                t.keys()
                    .find(|k| !GRANT.contains(&k.as_str()) && !own.contains(&k.as_str()))
            });
            if let Some(key) = unknown {
                return Err(ConfigError::Invalid(format!(
                    "unbekannter Schlüssel \"{key}\" in [[auth.{kind}]]"
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Config, ConfigError> {
        let config: Config = toml::from_str(text)?;
        check_grant_keys(text)?;
        config.validate()?;
        Ok(config)
    }

    const STORE: &str = "[[store]]\nname = \"a\"\ndata_dir = \"/x\"\n";
    const ANONYM: &str = "[auth]\nanonymous_loopback = true\n";

    fn key(extra: &str) -> String {
        format!(
            "{STORE}[[auth.key]]\nname = \"k\"\nsha256 = \"{}\"\nroles = [\"lesen\"]\n{extra}",
            "0".repeat(64)
        )
    }

    #[test]
    fn vorgaben_sind_eng() {
        let c = parse(&format!("{ANONYM}{STORE}")).unwrap();
        assert!(c.listen.ip().is_loopback());
        assert!(!c.access.unlabeled_visible && c.access.public_labels.is_empty());
        let err = parse(STORE).unwrap_err().to_string();
        assert!(err.contains("keine Anmeldung"), "{err}");
    }

    #[test]
    fn fremde_adresse_wird_mit_grund_abgelehnt() {
        for listen in [
            "0.0.0.0:1",
            "192.168.1.2:1",
            "[::]:1",
            "[::ffff:127.0.0.1]:1",
        ] {
            let err = parse(&format!("listen = \"{listen}\"\n{ANONYM}{STORE}")).unwrap_err();
            assert!(err.to_string().contains("nur auf Loopback"), "{err}");
        }
        let ohne_tls = format!("listen = \"0.0.0.0:1\"\n{}", key("stores = [\"a\"]"));
        let err = parse(&ohne_tls).unwrap_err();
        assert!(err.to_string().contains("[tls]"), "{err}");
    }

    #[test]
    fn tippfehler_und_nullgrenzen_werden_abgelehnt() {
        let store = format!("{ANONYM}{STORE}");
        assert!(parse(&format!("lisen = \"x\"\n{store}")).is_err());
        assert!(parse(&format!("[limits]\nmax_results = 0\n{store}")).is_err());
        assert!(parse("").is_err());
        assert!(parse(&format!("{store}{STORE}")).is_err());
    }

    #[test]
    fn rechte_ohne_bereich_oder_mit_tippfehler_werden_abgelehnt() {
        assert!(parse(&key("stores = [\"a\"]")).is_ok());
        for (extra, grund) in [
            ("", "stores"),
            ("stores = []", "stores"),
            ("stores = [\"fehlt\"]", "gibt es nicht"),
            (
                "stores = [\"a\"]\ncollection = [\"x\"]",
                "unbekannter Schlüssel",
            ),
            ("stores = [\"a\"]\nlabels = [\"\"]", "leeres Label"),
        ] {
            let err = parse(&key(extra)).unwrap_err().to_string();
            assert!(err.contains(grund), "{extra}: {err}");
        }
        let symmetrisch = format!(
            "[auth.oidc]\nissuer = \"https://a.example\"\naudience = \"c\"\nalgorithms = [\"HS256\"]\n{STORE}"
        );
        assert!(parse(&symmetrisch).is_err());
        for issuer in ["http://a.example", "a.example", "https://u:p@a.example"] {
            let text = format!("[auth.oidc]\nissuer = \"{issuer}\"\naudience = \"c\"\n{STORE}");
            assert!(parse(&text).is_err(), "{issuer}");
        }
    }
}
