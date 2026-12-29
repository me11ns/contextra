//! # Modul: auth
//!
//! **Zweck:** Wer fragt und was er sehen darf (`D-243` Nr. 3, `INV-ACL-1`): Zugriffsschlüssel,
//! Gruppen aus dem OIDC-Token und die ausdrücklich konfigurierte Ausnahme ohne Anmeldung.
//! Jedes Recht gilt nur in seinem Bereich: Labels einer Gruppe wirken nie in den Stores einer
//! anderen.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use contextra::Clock;
use ring::digest;
use ring::rand::{SecureRandom, SystemRandom};

use crate::config::{Access, AuthConfig, Grant, Role};
use crate::oidc::{Oidc, OidcError};

/// Kennzeichen eines Zugriffsschlüssels; ein JWT beginnt nie so.
const KEY_PREFIX: &str = "ctx_";
/// Gruppenname, der für jede angemeldete Person gilt.
const EVERYONE: &str = "*";

/// Neuer Zugriffsschlüssel und sein Hash für die Konfiguration. Der Schlüssel wird nirgends
/// gespeichert. `None`: Das System liefert keinen Zufall.
#[must_use]
pub fn generate_access_key() -> Option<(String, String)> {
    let mut secret = [0u8; 32];
    if SystemRandom::new().fill(&mut secret).is_err() {
        return None;
    }
    let key = format!("{KEY_PREFIX}{}", contextra::encode_hex(&secret));
    let hash = contextra::encode_hex(&hash(&key));
    Some((key, hash))
}

/// SHA-256 reicht: Schlüssel haben 256 Bit Zufall, Raten und Wörterbücher scheiden aus.
fn hash(key: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(digest::digest(&digest::SHA256, key.as_bytes()).as_ref());
    out
}

pub(crate) fn parse_hash(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (byte, pair) in out.iter_mut().zip(hex.as_bytes().chunks_exact(2)) {
        let Ok(Ok(value)) = std::str::from_utf8(pair).map(|p| u8::from_str_radix(p, 16)) else {
            return None;
        };
        *byte = value;
    }
    Some(out)
}

/// Warum eine Anfrage nicht angemeldet ist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthError {
    /// Fehlt oder ungültig.
    Unauthorized,
    /// Kein Schlüssel des Ausstellers bekannt und er ist nicht erreichbar.
    Unavailable,
}

/// Die Rechte eines Aufrufers.
#[derive(Debug, Clone, Default)]
pub(crate) struct Identity {
    /// Ohne Anmeldung: nur die Freigaben aus `[access]`.
    anonymous: bool,
    grants: Vec<Arc<Grant>>,
}

/// Was eine Suche in einer Collection sehen darf.
pub(crate) struct View {
    pub(crate) labels: BTreeSet<Box<str>>,
    pub(crate) unlabeled: bool,
}

fn reads(grant: &Grant) -> bool {
    grant.roles.contains(&Role::Lesen) || grant.roles.contains(&Role::Verwaltung)
}

impl Identity {
    pub(crate) fn may_search(&self) -> bool {
        self.anonymous || self.grants.iter().any(|g| reads(g))
    }

    pub(crate) fn sees_store(&self, store: &str) -> bool {
        self.anonymous
            || self
                .grants
                .iter()
                .any(|g| reads(g) && g.stores.contains(store))
    }

    /// `None`: Die Collection liegt außerhalb des Bereichs.
    pub(crate) fn view(&self, store: &str, collection: &str, access: &Access) -> Option<View> {
        let public = || access.public_labels.iter().map(|l| l.as_str().into());
        if self.anonymous {
            return Some(View {
                labels: public().collect(),
                unlabeled: access.unlabeled_visible,
            });
        }
        let mut covering = self
            .grants
            .iter()
            .filter(|g| {
                reads(g)
                    && g.stores.contains(store)
                    && (g.collections.is_empty() || g.collections.contains(collection))
            })
            .peekable();
        covering.peek()?;
        let mut view = View {
            labels: public().collect(),
            unlabeled: false,
        };
        for grant in covering {
            view.labels
                .extend(grant.labels.iter().map(|l| l.as_str().into()));
            view.unlabeled |= grant.roles.contains(&Role::Verwaltung);
        }
        Some(view)
    }

    /// Zustand samt Zählern. Die Zähler gelten für den ganzen Store, deshalb zählt nur ein
    /// Recht ohne Einschränkung auf Collections.
    pub(crate) fn administers(&self, store: &str) -> bool {
        self.grants.iter().any(|g| {
            g.roles.contains(&Role::Verwaltung)
                && g.stores.contains(store)
                && g.collections.is_empty()
        })
    }
}

struct AccessKey {
    grant: Arc<Grant>,
    expires_unix_s: Option<u64>,
}

pub(crate) struct Auth {
    anonymous: bool,
    keys: BTreeMap<[u8; 32], AccessKey>,
    groups: BTreeMap<String, Arc<Grant>>,
    oidc: Option<Oidc>,
    clock: Arc<dyn Clock>,
}

impl Auth {
    pub(crate) fn new(config: &AuthConfig, oidc: Option<Oidc>, clock: Arc<dyn Clock>) -> Self {
        Self {
            anonymous: config.anonymous_loopback,
            keys: config
                .keys
                .iter()
                .filter_map(|k| {
                    let key = AccessKey {
                        grant: Arc::new(k.grant.clone()),
                        expires_unix_s: k.expires_unix_s,
                    };
                    Some((parse_hash(&k.sha256)?, key))
                })
                .collect(),
            groups: config
                .groups
                .iter()
                .map(|g| (g.name.clone(), Arc::new(g.grant.clone())))
                .collect(),
            oidc,
            clock,
        }
    }

    pub(crate) fn anonymous_allowed(&self) -> bool {
        self.anonymous
    }

    /// `credential`: Inhalt von `Authorization: Bearer`. Eine ungültige Anmeldung fällt nie
    /// auf den Zugang ohne Anmeldung zurück.
    pub(crate) async fn identify(&self, credential: Option<&str>) -> Result<Identity, AuthError> {
        let Some(credential) = credential else {
            return if self.anonymous {
                Ok(Identity {
                    anonymous: true,
                    grants: Vec::new(),
                })
            } else {
                Err(AuthError::Unauthorized)
            };
        };
        if credential.starts_with(KEY_PREFIX) {
            // Verglichen wird der Hash: Aus der Laufzeit folgt nichts über den Schlüssel.
            let key = self.keys.get(&hash(credential));
            let now = self.clock.now_unix_nanos() / 1_000_000_000;
            return match key {
                Some(key) if key.expires_unix_s.is_none_or(|end| now < end) => Ok(Identity {
                    anonymous: false,
                    grants: vec![Arc::clone(&key.grant)],
                }),
                _ => Err(AuthError::Unauthorized),
            };
        }
        let Some(oidc) = &self.oidc else {
            return Err(AuthError::Unauthorized);
        };
        let groups = oidc.verify(credential).await.map_err(|e| match e {
            OidcError::Rejected => AuthError::Unauthorized,
            OidcError::Unavailable => AuthError::Unavailable,
        })?;
        let grants = groups
            .iter()
            .map(String::as_str)
            .chain([EVERYONE])
            .filter_map(|g| self.groups.get(g).cloned())
            .collect();
        Ok(Identity {
            anonymous: false,
            grants,
        })
    }
}
