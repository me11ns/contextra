//! # Modul: schedule
//!
//! **Zweck:** Eigener Takt für Löschfristen (`B-761`, `INV-DELETE-5`) und der Zustand, den
//! `GET /v1/health` zeigt. Bereinigung und Prüfung lesen die Platte blockierend und laufen
//! deshalb auf dem Blocking-Pool, nicht auf dem Executor.

use std::sync::Arc;
use std::time::Duration;

use contextra::builder::DeploymentProfile;
use contextra::{Clock, Contextra, EraseStage, PurgeDeadline, PurgeSchedule};
use serde::Serialize;
use tokio::sync::{watch, RwLock};

/// Ein geöffneter Store mit seinem zuletzt ermittelten Zustand.
pub(crate) struct Store {
    pub(crate) name: String,
    pub(crate) db: Arc<Contextra>,
    pub(crate) profile: DeploymentProfile,
    pub(crate) state: RwLock<StoreState>,
    pub(crate) source: Option<crate::source::Source>,
}

/// Ergebnis der letzten Prüfungen. Ein Fehlschlag bleibt stehen, bis ein Lauf `Purged`
/// erreicht.
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct StoreState {
    /// Unix-Sekunden der letzten Prüfung; `None`, solange noch keine lief.
    pub(crate) last_check_unix_s: Option<u64>,
    /// Unix-Sekunden des letzten Laufs, der `Purged` erreichte.
    pub(crate) last_purge_unix_s: Option<u64>,
    /// Warum die Löschfrist zurzeit nicht gehalten wird. Ohne Inhalte und Pfade.
    pub(crate) purge_failure: Option<String>,
    /// Letzter Fehlschlag seit dem Start. Bleibt stehen: Nach einem unvollständigen Lauf meldet
    /// schon der Wiederholungslauf ohne Rückstand `Purged` (`B-786`).
    pub(crate) last_failure: Option<String>,
    /// Betriebsprüfung ohne Befund.
    pub(crate) healthy: bool,
    /// Angenommene, noch nicht abgeschlossene Löschaufträge.
    pub(crate) pending_erasures: u64,
    /// Zurückgezogene, noch vorhandene Fassungen.
    pub(crate) retired_records: u64,
}

/// Läuft, bis `stop` wahr wird. Ein begonnener Lauf wird zu Ende geführt.
pub(crate) async fn run(
    stores: Arc<Vec<Store>>,
    clock: Arc<dyn Clock>,
    check: Duration,
    mut stop: watch::Receiver<bool>,
) {
    let new_schedule = |profile| {
        PurgeSchedule::with_clock(PurgeDeadline::for_profile(profile), Arc::clone(&clock))
    };
    let mut schedules: Vec<Option<PurgeSchedule>> = stores
        .iter()
        .map(|s| Some(new_schedule(s.profile)))
        .collect();
    let pause = stores
        .iter()
        .map(|s| new_schedule(s.profile).interval())
        .min()
        .map_or(check, |half| half.min(check));
    loop {
        for (store, slot) in stores.iter().zip(schedules.iter_mut()) {
            if *stop.borrow() {
                return;
            }
            let schedule = slot.take().unwrap_or_else(|| new_schedule(store.profile));
            *slot = tick(store, schedule, &clock).await;
        }
        tokio::select! {
            res = stop.changed() => if res.is_err() || *stop.borrow() {
                return;
            },
            () = tokio::time::sleep(pause) => {}
        }
    }
}

/// Eine Prüfung eines Stores. `None`: Der Lauf brach ab, der Taktgeber wird neu angelegt.
async fn tick(
    store: &Store,
    mut schedule: PurgeSchedule,
    clock: &Arc<dyn Clock>,
) -> Option<PurgeSchedule> {
    let db = Arc::clone(&store.db);
    let handle = tokio::runtime::Handle::current();
    let joined = tokio::task::spawn_blocking(move || {
        handle.block_on(async move {
            let purge = schedule.run_if_due(&db).await;
            let report = db.doctor().await;
            (schedule, purge, report)
        })
    })
    .await;
    let now = clock.now_unix_nanos() / 1_000_000_000;
    let mut state = store.state.write().await;
    state.last_check_unix_s = Some(now);
    let (schedule, purge, report) = match joined {
        Ok(done) => done,
        Err(e) => {
            tracing::error!(store = %store.name, error = %e, "Löschfrist: Lauf abgebrochen");
            state.purge_failure = Some("Lauf abgebrochen".into());
            state.last_failure = state.purge_failure.clone();
            state.healthy = false;
            return None;
        }
    };
    match purge {
        Ok(None) => {}
        Ok(Some(run)) if run.stage == Some(EraseStage::Purged) => {
            state.purge_failure = None;
            state.last_purge_unix_s = Some(now);
        }
        Ok(Some(run)) => {
            let why = format!(
                "Bereinigung unvollständig: stage={:?} disk_check={:?}",
                run.stage, run.disk_check
            );
            tracing::error!(store = %store.name, "Löschfrist: {why}");
            state.purge_failure = Some(why);
        }
        Err(e) => {
            tracing::error!(store = %store.name, error = %e, "Löschfrist: Bereinigung gescheitert");
            state.purge_failure = Some(format!("Bereinigung gescheitert (Klasse {:?})", e.class()));
        }
    }
    if let Some(why) = &state.purge_failure {
        state.last_failure = Some(why.clone());
    }
    match report {
        Ok(report) => {
            state.healthy = report.healthy();
            let open = report
                .erasures
                .open_jobs
                .saturating_add(report.erasures.pending_documents);
            state.pending_erasures = u64::try_from(open).unwrap_or(u64::MAX);
            state.retired_records = report.retired_records;
        }
        Err(e) => {
            tracing::error!(store = %store.name, error = %e, "Betriebsprüfung gescheitert");
            state.healthy = false;
        }
    }
    Some(schedule)
}
