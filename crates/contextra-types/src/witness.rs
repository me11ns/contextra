#![allow(deprecated)]
//! Restmessung und Kontexttypen für physische Löschnachweise (§4.2, §20.5).
//!
//! # Zweck & Architektur-Rolle: Ring 0
//!
//! Für gesetzliche und regulatorische Nachweise muss nachgewiesen werden,
//! dass gelöschte Daten weder im Speicher, noch im WAL oder in Vektor-/Text-Indizes
//! als Geisterdaten verbleiben.
//!
//! Dieses Modul definiert:
//! - `ScanMethod`: Angewandte Methodik bei der Restprüfung der Speicherschichten (deprecated).
//! - `RequestContext`: Autorisierungskontext mit `TenantId` und `TxId`.

#![forbid(unsafe_code)]
//!   Residual measurement and context types (§4.2, §20.5).
//!
//! # Architektur-Rolle
//! Ring 0 (Kern). Keine I/O- oder Asynchron-Abhängigkeiten.
//!
//! # Zweck
//! Stellt Grundtypen für Restmessungen (Residuen) und Anforderungskontexte für
//! Löschprozesse zur Verfügung.

use serde::{Deserialize, Serialize};

/// Scanner methodology applied during storage residue verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScanMethod {
    /// Direct structural scan of storage files, indices, or tables.
    Structural,
    /// Layer was not measured during this execution with specified reason.
    NotMeasured(String),
    /// Layer measurement is disabled due to feature configuration.
    FeatureDisabled,
}

/// Request context containing tenant and transaction identity for deletion operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestContext {
    /// Tenant identifier for authorization and scope isolation.
    pub tenant_id: crate::TenantId,
    /// Transaction ID allocated for the operation.
    pub tx_id: crate::TxId,
}

impl RequestContext {
    /// Creates a new `RequestContext`.
    ///
    /// # Parameter
    /// - `tenant_id`: Mandantenidentifikator.
    /// - `tx_id`: Zugeordnete Transaktions-ID.
    pub fn new(tenant_id: crate::TenantId, tx_id: crate::TxId) -> Self {
        Self { tenant_id, tx_id }
    }
}
