//! # Modul: oidc
//!
//! **Zweck:** Bearer-JWT gegen Discovery und JWKS des konfigurierten Ausstellers prüfen
//! (`B-1201`). Die einzigen ausgehenden Abrufe des Servers außer dem Embedding (`INV-EGRESS-1`):
//! nur zum Aussteller, ohne Umleitungen, mit Zeit- und Größengrenze. Das Token selbst verlässt
//! den Server nicht und steht in keinem Protokoll.
//!
//! JWT und Claims liest `jsonwebtoken`, die Signatur prüft `ring`.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use contextra::Clock;
use jsonwebtoken::crypto::{CryptoProvider, JwtVerifier, KeyUtils};
use jsonwebtoken::errors::{Error as JwtError, ErrorKind};
use jsonwebtoken::jwk::{Jwk, KeyAlgorithm, PublicKeyUse};
use jsonwebtoken::signature::{self, Verifier};
use jsonwebtoken::{Algorithm, AlgorithmFamily, DecodingKey, DecodingKeyKind, Validation};
use reqwest::Url;
use ring::signature as rsig;
use serde_json::{Map, Value};
use tokio::sync::{Mutex, RwLock};

use crate::config::{OidcConfig, SignatureAlgorithm};

/// Höchstens so viele Schlüssel eines Ausstellers werden behalten.
const MAX_KEYS: usize = 64;
const NANOS: u64 = 1_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OidcError {
    /// Token ungültig.
    Rejected,
    /// Es ist kein gültiger Schlüssel bekannt und der Aussteller nicht erreichbar.
    Unavailable,
}

fn loopback(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

/// `https`, `http` nur auf Loopback, ohne Zugangsdaten, Abfrage und Fragment.
pub(crate) fn issuer_url(issuer: &str) -> Option<Url> {
    let Ok(url) = Url::parse(issuer) else {
        return None;
    };
    let scheme = url.scheme() == "https" || (url.scheme() == "http" && loopback(&url));
    (scheme
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

struct SigningKey {
    kid: Option<String>,
    algorithm: Option<KeyAlgorithm>,
    key: DecodingKey,
}

impl SigningKey {
    /// Nur öffentliche RSA- und EC-Schlüssel zum Signieren.
    fn from_jwk(jwk: &Jwk) -> Option<Self> {
        if jwk
            .common
            .public_key_use
            .as_ref()
            .is_some_and(|u| *u != PublicKeyUse::Signature)
        {
            return None;
        }
        // Ein unbrauchbarer Schlüssel im Satz ist kein Fehler; fehlt danach jeder, meldet es
        // der Abruf.
        let Ok(key) = DecodingKey::from_jwk(jwk) else {
            return None;
        };
        matches!(key.family(), AlgorithmFamily::Rsa | AlgorithmFamily::Ec).then(|| Self {
            kid: jwk.common.key_id.clone(),
            algorithm: jwk.common.key_algorithm,
            key,
        })
    }

    fn fits(&self, algorithm: Algorithm) -> bool {
        self.key.family() == algorithm.family()
            && self
                .algorithm
                .is_none_or(|a| format!("{a:?}") == format!("{algorithm:?}"))
    }
}

struct Keys {
    fetched_ns: u64,
    keys: Vec<Arc<SigningKey>>,
}

struct Source {
    client: reqwest::Client,
    issuer: String,
    fetch_max_bytes: usize,
    cache: RwLock<Option<Keys>>,
    clock: Arc<dyn Clock>,
}

pub(crate) struct Oidc {
    source: Arc<Source>,
    /// Zeitpunkt des letzten Abrufs; die Sperre lässt nur einen zugleich zu.
    last_attempt: Arc<Mutex<Option<u64>>>,
    audience: String,
    groups_claim: String,
    algorithms: Vec<Algorithm>,
    leeway_s: u64,
    refresh_ns: u64,
    expire_ns: u64,
    min_interval_ns: u64,
}

impl Oidc {
    /// Ruft noch nichts ab: Ein nicht erreichbarer Aussteller verhindert den Start nicht, seine
    /// Token werden aber abgewiesen.
    pub(crate) fn new(
        config: &OidcConfig,
        ca_pem: Option<&[u8]>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, String> {
        let url = issuer_url(&config.issuer).ok_or("Aussteller ist keine zulässige Adresse")?;
        let timeout = Duration::from_millis(config.fetch_timeout_ms);
        let mut client = reqwest::Client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .https_only(url.scheme() == "https");
        if loopback(&url) {
            client = client.no_proxy();
        }
        if let Some(pem) = ca_pem {
            let certs = reqwest::Certificate::from_pem_bundle(pem).map_err(|e| e.to_string())?;
            if certs.is_empty() {
                return Err("ca_file enthält kein Zertifikat".into());
            }
            for cert in certs {
                client = client.add_root_certificate(cert);
            }
        }
        install_provider();
        Ok(Self {
            source: Arc::new(Source {
                client: client.build().map_err(|e| e.to_string())?,
                issuer: config.issuer.clone(),
                fetch_max_bytes: config.fetch_max_bytes,
                cache: RwLock::new(None),
                clock,
            }),
            last_attempt: Arc::new(Mutex::new(None)),
            audience: config.audience.clone(),
            groups_claim: config.groups_claim.clone(),
            algorithms: config.algorithms.iter().map(|a| algorithm(*a)).collect(),
            leeway_s: config.leeway_s,
            refresh_ns: config.keys_refresh_s.saturating_mul(NANOS),
            expire_ns: config.keys_expire_s.saturating_mul(NANOS),
            min_interval_ns: config.keys_min_interval_s.saturating_mul(NANOS),
        })
    }

    /// Prüft Signatur, `iss`, `aud`, `exp` und `nbf`; liefert die Gruppen.
    pub(crate) async fn verify(&self, token: &str) -> Result<BTreeSet<String>, OidcError> {
        // `none` und unbekannte Verfahren scheitern schon am Lesen des Kopfes.
        let header = jsonwebtoken::decode_header(token).map_err(|_| OidcError::Rejected)?;
        if !self.algorithms.contains(&header.alg) {
            return Err(OidcError::Rejected);
        }
        let key = self.key(header.kid.as_deref(), header.alg).await?;
        let mut validation = Validation::new(header.alg);
        validation.leeway = self.leeway_s;
        validation.validate_nbf = true;
        validation.set_required_spec_claims(&["exp", "iss", "aud"]);
        validation.set_issuer(&[&self.source.issuer]);
        validation.set_audience(&[&self.audience]);
        let claims = jsonwebtoken::decode::<Map<String, Value>>(token, &key.key, &validation)
            .map_err(|e| {
                // Nur die Art: Meldungen zum Inhalt können Claim-Werte nennen.
                tracing::debug!(grund = reason(e.kind()), "Token abgewiesen");
                OidcError::Rejected
            })?
            .claims;
        Ok(claims
            .get(&self.groups_claim)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|g| g.as_str().map(str::to_owned))
            .collect())
    }

    /// Schlüssel und Alter des Bestands, `None` als Alter: noch nie abgerufen.
    async fn cached(
        &self,
        kid: Option<&str>,
        algorithm: Algorithm,
    ) -> (Option<Arc<SigningKey>>, Option<u64>) {
        let cache = self.source.cache.read().await;
        let Some(keys) = cache.as_ref() else {
            return (None, None);
        };
        let age = self
            .source
            .clock
            .monotonic_nanos()
            .saturating_sub(keys.fetched_ns);
        let mut fitting = keys
            .keys
            .iter()
            .filter(|k| k.fits(algorithm) && (kid.is_none() || k.kid.as_deref() == kid));
        // Ohne `kid` nur, wenn die Wahl eindeutig ist.
        let key = match (fitting.next(), fitting.next()) {
            (Some(key), second) if kid.is_some() || second.is_none() => Some(Arc::clone(key)),
            _ => None,
        };
        (key, Some(age))
    }

    async fn key(
        &self,
        kid: Option<&str>,
        algorithm: Algorithm,
    ) -> Result<Arc<SigningKey>, OidcError> {
        let (key, age) = self.cached(kid, algorithm).await;
        let usable = key.filter(|_| age.is_some_and(|a| a < self.expire_ns));
        match &usable {
            Some(key) if age.is_some_and(|a| a < self.refresh_ns) => return Ok(Arc::clone(key)),
            // Ein bekannter Schlüssel wartet nicht auf einen laufenden Abruf.
            Some(key) if self.last_attempt.try_lock().is_err() => return Ok(Arc::clone(key)),
            _ => {}
        }
        self.refresh().await;
        let (key, age) = self.cached(kid, algorithm).await;
        let known = age.is_some_and(|a| a < self.expire_ns);
        match key.filter(|_| known) {
            Some(key) => Ok(key),
            None if known => Err(OidcError::Rejected),
            None => Err(OidcError::Unavailable),
        }
    }

    /// Ein Abruf zugleich und höchstens einer je Mindestabstand, damit erfundene Kennungen den
    /// Aussteller nicht belasten. Als eigene Aufgabe: Ein abgebrochener Aufrufer bricht den
    /// Abruf nicht ab.
    async fn refresh(&self) {
        let mut last = Arc::clone(&self.last_attempt).lock_owned().await;
        let now = self.source.clock.monotonic_nanos();
        if last.is_some_and(|t| now.saturating_sub(t) < self.min_interval_ns) {
            return;
        }
        *last = Some(now);
        let source = Arc::clone(&self.source);
        let task = tokio::spawn(async move {
            let _single = last;
            match source.fetch().await {
                Ok(keys) => *source.cache.write().await = Some(keys),
                Err(why) => {
                    tracing::warn!(grund = %why, "Schlüssel des Ausstellers nicht abrufbar")
                }
            }
        });
        if let Err(e) = task.await {
            tracing::error!(error = %e, "Abruf beim Aussteller abgebrochen");
        }
    }
}

impl Source {
    async fn json(&self, url: Url) -> Result<Value, String> {
        let mut response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status().as_u16()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| e.without_url().to_string())?
        {
            if body.len().saturating_add(chunk.len()) > self.fetch_max_bytes {
                return Err("Antwort größer als fetch_max_bytes".into());
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|e| e.to_string())
    }

    async fn fetch(&self) -> Result<Keys, String> {
        let issuer = issuer_url(&self.issuer).ok_or("Aussteller ungültig")?;
        let discovery = format!(
            "{}/.well-known/openid-configuration",
            self.issuer.trim_end_matches('/')
        );
        let discovery = Url::parse(&discovery).map_err(|e| e.to_string())?;
        let document = self.json(discovery).await?;
        if document.get("issuer").and_then(Value::as_str) != Some(self.issuer.as_str()) {
            return Err("Discovery nennt einen anderen Aussteller".into());
        }
        let jwks = document
            .get("jwks_uri")
            .and_then(Value::as_str)
            .ok_or("Discovery ohne jwks_uri")?;
        let jwks = Url::parse(jwks).map_err(|e| e.to_string())?;
        if jwks.scheme() != "https"
            && !(issuer.scheme() == "http" && jwks.scheme() == "http" && loopback(&jwks))
        {
            return Err("jwks_uri ist keine zulässige Adresse".into());
        }
        let fetched_ns = self.clock.monotonic_nanos();
        let set = self.json(jwks).await?;
        // Einzeln lesen: Ein unbekannter Schlüsseltyp verwirft nicht den ganzen Satz.
        let keys: Vec<_> = set
            .get("keys")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| match serde_json::from_value::<Jwk>(v.clone()) {
                Ok(jwk) => Some(jwk),
                Err(e) => {
                    tracing::debug!(error = %e, "Schlüssel im JWKS übersprungen");
                    None
                }
            })
            .filter_map(|jwk| SigningKey::from_jwk(&jwk).map(Arc::new))
            .take(MAX_KEYS)
            .collect();
        if keys.is_empty() {
            return Err("JWKS ohne brauchbaren Schlüssel".into());
        }
        Ok(Keys { fetched_ns, keys })
    }
}

fn reason(kind: &ErrorKind) -> &'static str {
    match kind {
        ErrorKind::ExpiredSignature => "abgelaufen",
        ErrorKind::ImmatureSignature => "noch nicht gültig",
        ErrorKind::InvalidSignature => "Signatur",
        ErrorKind::InvalidIssuer => "Aussteller",
        ErrorKind::InvalidAudience => "Empfänger",
        ErrorKind::MissingRequiredClaim(_) => "Claim fehlt",
        _ => "sonstiges",
    }
}

fn algorithm(a: SignatureAlgorithm) -> Algorithm {
    match a {
        SignatureAlgorithm::RS256 => Algorithm::RS256,
        SignatureAlgorithm::RS384 => Algorithm::RS384,
        SignatureAlgorithm::RS512 => Algorithm::RS512,
        SignatureAlgorithm::PS256 => Algorithm::PS256,
        SignatureAlgorithm::PS384 => Algorithm::PS384,
        SignatureAlgorithm::PS512 => Algorithm::PS512,
        SignatureAlgorithm::ES256 => Algorithm::ES256,
        SignatureAlgorithm::ES384 => Algorithm::ES384,
    }
}

/// Öffentlicher Schlüssel und Verfahren für `ring`.
struct RingVerifier {
    algorithm: Algorithm,
    key: DecodingKey,
}

impl Verifier<Vec<u8>> for RingVerifier {
    fn verify(&self, message: &[u8], signature: &Vec<u8>) -> Result<(), signature::Error> {
        let rsa: &rsig::RsaParameters = match self.algorithm {
            Algorithm::RS256 => &rsig::RSA_PKCS1_2048_8192_SHA256,
            Algorithm::RS384 => &rsig::RSA_PKCS1_2048_8192_SHA384,
            Algorithm::RS512 => &rsig::RSA_PKCS1_2048_8192_SHA512,
            Algorithm::PS256 => &rsig::RSA_PSS_2048_8192_SHA256,
            Algorithm::PS384 => &rsig::RSA_PSS_2048_8192_SHA384,
            Algorithm::PS512 => &rsig::RSA_PSS_2048_8192_SHA512,
            Algorithm::ES256 | Algorithm::ES384 => {
                let DecodingKeyKind::SecretOrDer(point) = self.key.kind() else {
                    return Err(signature::Error::new());
                };
                let curve = if self.algorithm == Algorithm::ES256 {
                    &rsig::ECDSA_P256_SHA256_FIXED
                } else {
                    &rsig::ECDSA_P384_SHA384_FIXED
                };
                return rsig::UnparsedPublicKey::new(curve, point)
                    .verify(message, signature)
                    .map_err(|_| signature::Error::new());
            }
            _ => return Err(signature::Error::new()),
        };
        let DecodingKeyKind::RsaModulusExponent { n, e } = self.key.kind() else {
            return Err(signature::Error::new());
        };
        rsig::RsaPublicKeyComponents { n, e }
            .verify(rsa, message, signature)
            .map_err(|_| signature::Error::new())
    }
}

impl JwtVerifier for RingVerifier {
    fn algorithm(&self) -> Algorithm {
        self.algorithm
    }
}

fn verifier(algorithm: &Algorithm, key: &DecodingKey) -> Result<Box<dyn JwtVerifier>, JwtError> {
    let fits = matches!(key.family(), AlgorithmFamily::Rsa | AlgorithmFamily::Ec)
        && key.family() == algorithm.family();
    if !fits {
        return Err(ErrorKind::InvalidAlgorithm.into());
    }
    Ok(Box::new(RingVerifier {
        algorithm: *algorithm,
        key: key.clone(),
    }))
}

/// Nur prüfen, nie signieren; die Hilfen für private Schlüssel liefern Fehler statt Abbruch.
static PROVIDER: CryptoProvider = CryptoProvider {
    signer_factory: |_, _| Err(ErrorKind::UnsupportedAlgorithm.into()),
    verifier_factory: verifier,
    key_utils: KeyUtils {
        rsa_pub_components_from_private_key: |_| Err(ErrorKind::UnsupportedAlgorithm.into()),
        rsa_pub_components_from_public_key: |_| Err(ErrorKind::UnsupportedAlgorithm.into()),
        ec_pub_components_from_private_key: |_, _| Err(ErrorKind::UnsupportedAlgorithm.into()),
        ed_pub_components_from_private_key: |_, _| Err(ErrorKind::UnsupportedAlgorithm.into()),
        compute_digest: |_, _| Err(ErrorKind::UnsupportedAlgorithm.into()),
    },
};

fn install_provider() {
    // Scheitert nur, wenn schon einer gesetzt ist: dieser, von einem früheren Start.
    if PROVIDER.install_default().is_err() {
        tracing::debug!("Prüfverfahren war schon gesetzt");
    }
}

#[cfg(test)]
mod tests;
