//! # Contextra Server (Ring 4, `D-243` Nr. 1)
//!
//! Ein Prozess als einziger Besitzer der Stores: Er hält ihre Verzeichnissperren, liest für
//! seine Aufrufer über REST unter `/v1` und über MCP unter `/mcp` (`B-1203`, nur lesend), hält
//! die Löschfristen (`B-761`) und endet geordnet.
//! Er komponiert ausschließlich über die Fassade `contextra` (I-FAS-1); der Kern bekommt keinen
//! Netzwerkport (`INV-EGRESS-1`).
//!
//! **Anmeldung (`B-1201`, `D-243` Nr. 3):** OIDC für Menschen, Zugriffsschlüssel für Programme,
//! vier Rollen, Gruppen auf Labels, „ohne Recht unsichtbar“ (`INV-ACL-1`). Kennwörter gibt es
//! nicht. Ohne Anmeldung antwortet der Server nur auf ausdrückliche Einstellung und nur auf
//! Loopback; dann sind allein die Freigaben aus `[access]` sichtbar.

#![forbid(unsafe_code)]

mod api;
mod auth;
pub mod config;
mod mcp;
mod net;
mod oidc;
mod ops;
mod schedule;
mod server;
mod source;

pub use auth::generate_access_key;
pub use config::{Config, ConfigError};
pub use server::{confirm_removals, Server, ServerError};
