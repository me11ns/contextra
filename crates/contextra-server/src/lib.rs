//! # Contextra Server (Ring 4, `D-243` Nr. 1)
//!
//! Ein Prozess als einziger Besitzer der Stores: Er hält ihre Verzeichnissperren, beantwortet
//! `GET /v1/health` und `POST /v1/search`, hält die Löschfristen (`B-761`) und endet geordnet.
//! Er komponiert ausschließlich über die Fassade `contextra` (I-FAS-1); der Kern bekommt keinen
//! Netzwerkport (`INV-EGRESS-1`).
//!
//! **Ohne Anmeldung (bis `B-1201`):** Jede Anfrage hat keine eigenen Rechte. Sichtbar sind nur
//! Dokumente mit einem Label aus `access.public_labels` und, nur wenn konfiguriert, Dokumente
//! ohne Label. Ohne ausdrückliche Einstellung lauscht der Server nur auf Loopback.

#![forbid(unsafe_code)]

mod api;
pub mod config;
mod net;
mod schedule;
mod server;

pub use config::{Config, ConfigError};
pub use server::{Server, ServerError};
