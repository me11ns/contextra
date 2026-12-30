//! Meldung geänderter oder gelöschter Dokumentinhalte an Module, die Ableitungen davon
//! halten (`D-248` Regeln 1 und 4).

use contextra_types::{CollectionName, DocKey, TenantId};

/// Wessen Inhalt sich ändert.
#[derive(Debug, Clone, Copy)]
pub enum ContentScope<'a> {
    /// Einzelne Dokumente einer Collection.
    Documents {
        /// Mandant.
        tenant: TenantId,
        /// Collection.
        collection: &'a CollectionName,
        /// Betroffene Dokumentschlüssel.
        doc_keys: &'a [DocKey],
    },
    /// Eine ganze Collection.
    Collection {
        /// Mandant.
        tenant: TenantId,
        /// Collection.
        collection: &'a CollectionName,
    },
    /// Alles eines Mandanten.
    Tenant {
        /// Mandant.
        tenant: TenantId,
    },
}

/// Hält Ableitungen von Dokumentinhalten und muss sie verwerfen.
///
/// Der Kern ruft synchron vor und nach jeder Änderung, auch wenn sie scheitert. Die
/// Umsetzung darf nicht scheitern, nicht blockieren und den Kern nicht zurückrufen.
pub trait ContentObserver: Send + Sync {
    /// Der Inhalt in `scope` wird oder wurde überschrieben, zurückgezogen oder gelöscht.
    fn content_changed(&self, scope: &ContentScope<'_>);
}
