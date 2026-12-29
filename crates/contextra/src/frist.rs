//! # Modul: frist
//!
//! **Zweck:** Suche und Recall mit Frist an der Fassade (`B-45f`, `D-186`), damit ein Server jede
//! Anfrage begrenzen kann. Freie Funktionen, weil `Contextra` das Methodenlimit erreicht hat
//! (`I-FAS-2`).

use std::sync::Arc;
use std::time::Duration;

use contextra_engine::{
    CollectionHandle, Principal, RecallContext, RecallOptions, SearchQuery, SearchResponse,
};
use contextra_ports::clock::{Clock, DeadlineTimer};
use contextra_ports::BoxFuture;
use contextra_types::{CollectionName, ContextraError, SearchBudget};

use crate::Contextra;

/// [`DeadlineTimer`] über Tokio. `clock` muss die Uhr des Stores sein
/// ([`ContextraBuilder::with_clock`](crate::ContextraBuilder::with_clock)), denn deren monotone
/// Zeit beginnt bei jeder Instanz neu.
#[derive(Clone)]
pub struct TokioDeadlineTimer {
    clock: Arc<dyn Clock>,
}

impl TokioDeadlineTimer {
    /// Timer auf der Uhr `clock`.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self { clock }
    }
}

impl DeadlineTimer for TokioDeadlineTimer {
    fn sleep_until_mono_ns(&self, deadline_mono_ns: u64) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            loop {
                let now = self.clock.monotonic_nanos();
                if now >= deadline_mono_ns {
                    return;
                }
                tokio::time::sleep(Duration::from_nanos(deadline_mono_ns - now)).await;
            }
        })
    }
}

/// Anfrage mit den Rechten von `principal`. Das Einbetten zählt zur Frist: Läuft sie dabei ab
/// oder fällt der Provider aus, wird nur im Text gesucht und das Signal
/// [`DegradedSignal::Embedder`](crate::DegradedSignal::Embedder) gesetzt.
async fn query_within(
    db: &Contextra,
    handle: &CollectionHandle,
    query: &str,
    k: usize,
    principal: Principal,
    budget: &SearchBudget,
    timer: &dyn DeadlineTimer,
) -> (SearchQuery, bool) {
    let mut search = SearchQuery::new(db.tenant(), k);
    search.principal = principal;
    search.text = Some(query.to_string());
    let mut degraded = false;
    if let Some((embedder, _)) = db.provider().ready().filter(|_| handle.dimension() > 0) {
        tokio::select! {
            biased;
            vector = embedder.embed(query) => match vector {
                Ok(vector) => search.vector = Some(vector),
                Err(_) => degraded = true,
            },
            () = timer.sleep_until_mono_ns(budget.signal_deadline_ns) => degraded = true,
        }
    }
    (search, degraded)
}

/// Wie [`Contextra::search_text`], aber mit den Rechten von `principal` und der Frist `budget`.
/// Läuft sie ab, kommt das bis dahin Gefundene mit `deadline_hit` zurück; leere `hits` heißen
/// dann „unbekannt“.
///
/// # Errors
/// `NotFound` (Collection fehlt oder fremder Mandant), sonst unverändert aus der Engine.
pub async fn search_within(
    db: &Contextra,
    collection: &CollectionName,
    query: &str,
    k: usize,
    principal: Principal,
    budget: &SearchBudget,
    timer: &dyn DeadlineTimer,
) -> Result<SearchResponse, ContextraError> {
    let handle = db.collection(collection).await?;
    let (search, degraded) = query_within(db, &handle, query, k, principal, budget, timer).await;
    let mut response = handle.search_within(search, budget, timer).await?;
    db.mark_degraded(degraded, &mut response.degraded_signals);
    response.degraded = !response.degraded_signals.is_empty();
    Ok(response)
}

/// Wie [`Contextra::recall`], aber mit Rechten und Frist wie [`search_within`].
///
/// # Errors
/// Wie [`search_within`], dazu die Fehler des Packers.
pub async fn recall_within(
    db: &Contextra,
    collection: &CollectionName,
    query: &str,
    opts: RecallOptions,
    principal: Principal,
    budget: &SearchBudget,
    timer: &dyn DeadlineTimer,
) -> Result<RecallContext, ContextraError> {
    let handle = db.collection(collection).await?;
    let k = opts.candidate_k;
    let (search, degraded) = query_within(db, &handle, query, k, principal, budget, timer).await;
    let mut context = handle.recall_within(search, opts, budget, timer).await?;
    db.mark_degraded(degraded, &mut context.degraded_signals);
    context.degraded = !context.degraded_signals.is_empty();
    Ok(context)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{ContextraBuilder, SystemClock};

    /// `B-45f`: Ein abgelaufenes Budget liefert eine gekennzeichnete Antwort, ein offenes die
    /// Treffer.
    #[tokio::test]
    async fn frist_kennzeichnet_und_recall_findet() {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
        let db = ContextraBuilder::new(dir.path())
            .with_clock(Arc::clone(&clock))
            .build()
            .await
            .unwrap();
        let quelle = tempfile::tempdir().unwrap();
        let datei = quelle.path().join("notiz.txt");
        std::fs::write(&datei, "Der Bescheid liegt im Archiv.").unwrap();
        let name = CollectionName::try_new("akten".to_string()).unwrap();
        db.ingest_path(&name, &datei).await.unwrap();
        let timer = TokioDeadlineTimer::new(Arc::clone(&clock));
        let principal = Principal::for_tenant(db.tenant());

        let ab = SearchBudget::new(clock.monotonic_nanos(), Duration::ZERO);
        let leer = search_within(&db, &name, "Bescheid", 5, principal.clone(), &ab, &timer)
            .await
            .unwrap();
        assert!(
            leer.deadline_hit && leer.degraded && leer.hits.is_empty(),
            "{leer:?}"
        );

        let offen = SearchBudget::new(clock.monotonic_nanos(), Duration::from_secs(30));
        let voll = recall_within(
            &db,
            &name,
            "Bescheid",
            RecallOptions::default(),
            principal,
            &offen,
            &timer,
        )
        .await
        .unwrap();
        assert!(voll.context.contains("Bescheid"), "{}", voll.context);
        db.close().await.unwrap();
    }
}
