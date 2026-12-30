//! Feature `graph`: zeitlich gültige Kanten und Traversierung an der Fassade (`D-248`,
//! `B-1237`).
//!
//! Kanten sind die Relationen der Chunks ([`ChunkRelations`](crate::ChunkRelations)); hier
//! entsteht kein zweiter Speicher. Jede Abfrage lädt aus genau einem Stand mit den Rechten
//! der Instanz einen begrenzten Ausschnitt und verwirft ihn danach. `erase`, `delete`,
//! Überschreiben, ACL und Neustart wirken deshalb wie auf den Chunk selbst.

use std::collections::BTreeSet;

use contextra_engine::ScopeOpts;
pub use contextra_graph::{Edge, GraphConfig, Ranking, Reached, TemporalGraph, Traversal};
use contextra_types::{CollectionName, ContextraError};

use crate::{Contextra, RelationHit, TimeScope};

/// Graph-Abfragen einer geöffneten Instanz.
#[derive(Clone, Copy)]
pub struct Graph<'a> {
    db: &'a Contextra,
    config: GraphConfig,
}

/// Prüft die Grenzen und liefert die Abfragen.
///
/// # Errors
/// `InvalidInput` bei ungültiger Konfiguration.
pub fn view(db: &Contextra, config: GraphConfig) -> Result<Graph<'_>, ContextraError> {
    config.validate()?;
    Ok(Graph { db, config })
}

fn edge(hit: RelationHit) -> Edge {
    Edge {
        label: hit.relation.label,
        members: hit.relation.members,
        directed: hit.relation.directed,
        weight_permille: hit.relation.weight_permille,
        valid_from_ms: hit.relation.valid_from_ms,
        valid_to_ms: hit.relation.valid_to_ms,
        doc_key: hit.doc_key,
        chunk_index: hit.chunk_index,
    }
}

impl Graph<'_> {
    async fn load(
        &self,
        collection: &CollectionName,
        starts: &BTreeSet<String>,
        time: &TimeScope,
    ) -> Result<TemporalGraph, ContextraError> {
        let handle = self.db.collection(collection).await?;
        let principal = crate::acl::principal(self.db);
        handle.with_relations(&principal, ScopeOpts::default(), time, |relations| {
            TemporalGraph::load(self.config, starts, |entity, limit| {
                relations(entity, limit).into_iter().map(edge).collect()
            })
        })?
    }

    /// Entitäten, die von `starts` aus über in `time` gültige Kanten erreichbar sind.
    ///
    /// # Errors
    /// `NotFound` ohne Collection, `InvalidInput` bei zu vielen Startentitäten.
    pub async fn traverse(
        &self,
        collection: &CollectionName,
        starts: &BTreeSet<String>,
        time: &TimeScope,
    ) -> Result<Traversal, ContextraError> {
        self.load(collection, starts, time)
            .await?
            .traverse(starts, time.valid_at_ms)
    }

    /// Personalisierter PageRank ab `seeds` im Ausschnitt bis `max_depth`.
    ///
    /// # Errors
    /// Wie [`Self::traverse`].
    pub async fn pagerank(
        &self,
        collection: &CollectionName,
        seeds: &BTreeSet<String>,
        time: &TimeScope,
    ) -> Result<Ranking, ContextraError> {
        self.load(collection, seeds, time)
            .await?
            .pagerank(seeds, time.valid_at_ms)
    }
}
