//! # Modul: source
//!
//! **Zweck:** Abgleich der Dateifreigabe je Store (`B-1204`, `D-243` Nr. 4): Rechtedatei
//! lesen, eigener Takt, dauerhafter Stand, Bestätigung des Betreibers. Die Schutzregeln selbst
//! stehen in `contextra::sync_share`.
//!
//! Der Lauf hängt an keiner Anfrage und wird darum nie mit ihr abgebrochen; das geordnete Ende
//! hält ihn zwischen zwei Dateien an und wartet. Zustand und Protokoll tragen weder Pfade noch
//! Inhalte.

use std::collections::BTreeSet;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use contextra::{
    replace_file_durably, sync_share, Clock, CollectionName, Contextra, ShareSync, SyncReport,
    BLOCKED_LABEL,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, RwLock};

use crate::config::SourceConfig;
use crate::schedule::Store;

/// Größte Rechtedatei.
const MAX_RIGHTS_BYTES: u64 = 1 << 20;
/// Größte Zahl an Labels einer Regel (Grenze der Engine).
const MAX_LABELS: usize = 32;

/// Konfiguration und Stand der Quelle eines Stores.
pub(crate) struct Source {
    pub(crate) config: SourceConfig,
    pub(crate) state: RwLock<SourceState>,
}

impl Source {
    /// Lädt den letzten Stand; ein unlesbarer steht als Fehler darin.
    pub(crate) fn open(config: SourceConfig) -> Self {
        let state = match read_limited(&config.state_file, MAX_RIGHTS_BYTES) {
            Ok(None) => SourceState::default(),
            Ok(Some(text)) => serde_json::from_str(&text).unwrap_or_else(|_| SourceState {
                error: Some("gespeicherter Stand ungültig".into()),
                ..SourceState::default()
            }),
            Err(e) => SourceState {
                error: Some(format!("gespeicherter Stand nicht lesbar: {}", e.kind())),
                ..SourceState::default()
            },
        };
        Self {
            config,
            state: RwLock::new(state),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Status {
    /// Noch kein beendeter Lauf.
    #[default]
    Never,
    Ok,
    /// Freigabe nicht erreichbar oder ohne Markierung; nichts wurde gelöscht.
    Unavailable,
    /// Löschungen warten auf Bestätigung.
    Pending,
    /// Teile ließen sich nicht lesen oder verarbeiten.
    Incomplete,
    /// Der Lauf scheiterte; `error` nennt den Grund.
    Error,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Pending {
    pub(crate) count: usize,
    pub(crate) token: String,
}

/// Zähler des letzten Laufs, siehe `contextra::SyncReport`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Counts {
    added: u32,
    updated: u32,
    unchanged: u32,
    restricted: u32,
    removed: u32,
    unproven: u32,
    held: u32,
    moved: u32,
    unmapped: u32,
    failed: u32,
    unreadable: u32,
    unclear: u32,
}

impl From<&SyncReport> for Counts {
    fn from(r: &SyncReport) -> Self {
        Self {
            added: r.added,
            updated: r.updated,
            unchanged: r.unchanged,
            restricted: r.restricted,
            removed: r.removed,
            unproven: r.unproven,
            held: r.held,
            moved: r.moved,
            unmapped: r.unmapped,
            failed: r.failed,
            unreadable: r.unreadable,
            unclear: r.unclear,
        }
    }
}

/// Stand einer Quelle, dauerhaft in `state_file` und im Zustand für die Verwaltung.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SourceState {
    pub(crate) status: Status,
    pub(crate) running: bool,
    pub(crate) last_run_unix_s: Option<u64>,
    /// Letzter vollständiger Lauf ohne Rückstand.
    pub(crate) last_success_unix_s: Option<u64>,
    pub(crate) error: Option<String>,
    pub(crate) pending: Option<Pending>,
    pub(crate) last: Counts,
    /// Regeln der Rechtedatei, die auf nichts passten: etwa ein umbenannter Ordner, dessen
    /// Inhalt jetzt unter einer weiteren Regel liegt.
    pub(crate) unused_rules: u32,
}

impl SourceState {
    pub(crate) fn degraded(&self) -> bool {
        !matches!(self.status, Status::Ok | Status::Never) || self.error.is_some()
    }
}

/// Eine Regel: Pfad relativ zur Wurzel und die Labels darunter.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    pfad: String,
    labels: BTreeSet<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RightsFile {
    #[serde(default)]
    regel: Vec<Rule>,
}

/// Zuordnung Pfad → Labels. Die längste passende Regel gilt allein.
#[derive(Debug)]
struct Rights {
    rules: Vec<(PathBuf, BTreeSet<String>, AtomicBool)>,
}

impl Rights {
    /// Meldungen nennen Regelnummern, keine Pfade.
    fn parse(text: &str) -> Result<Self, String> {
        let file: RightsFile = toml::from_str(text).map_err(|e| {
            let line = e
                .span()
                .and_then(|span| text.get(..span.start))
                .map_or(0, |before| before.matches('\n').count() + 1);
            format!("Rechtedatei: ungültig (Zeile {line})")
        })?;
        if file.regel.is_empty() {
            return Err("Rechtedatei: keine [[regel]]".into());
        }
        let mut rules: Vec<(PathBuf, BTreeSet<String>, AtomicBool)> = Vec::new();
        for (number, rule) in (1..).zip(file.regel) {
            let invalid = |why: &str| Err(format!("Rechtedatei: Regel {number}: {why}"));
            let raw = if rule.pfad == "." { "" } else { &rule.pfad };
            let path = Path::new(raw);
            if !path.components().all(|c| matches!(c, Component::Normal(_))) {
                return invalid("pfad muss relativ sein, ohne \".\" und \"..\"");
            }
            if rule.labels.is_empty()
                || rule.labels.len() > MAX_LABELS
                || rule.labels.iter().any(|l| l.trim().is_empty())
            {
                return invalid("1 bis 32 nichtleere labels angeben");
            }
            if rule.labels.contains(BLOCKED_LABEL) {
                return invalid("reserviertes Label");
            }
            if rules.iter().any(|(other, ..)| other == path) {
                return invalid("pfad doppelt");
            }
            rules.push((path.to_path_buf(), rule.labels, AtomicBool::new(false)));
        }
        Ok(Self { rules })
    }

    fn labels_for(&self, relative: &Path) -> Option<BTreeSet<String>> {
        let (_, labels, used) = self
            .rules
            .iter()
            .filter(|(prefix, ..)| relative.starts_with(prefix))
            .max_by_key(|(prefix, ..)| prefix.components().count())?;
        used.store(true, Ordering::Relaxed);
        Some(labels.clone())
    }

    fn unused(&self) -> u32 {
        let unused = self
            .rules
            .iter()
            .filter(|(.., used)| !used.load(Ordering::Relaxed))
            .count();
        u32::try_from(unused).unwrap_or(u32::MAX)
    }
}

/// `None`: Die Datei gibt es nicht.
fn read_limited(path: &Path, limit: u64) -> std::io::Result<Option<String>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut text = String::new();
    file.take(limit.saturating_add(1))
        .read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(ErrorKind::FileTooLarge.into());
    }
    Ok(Some(text))
}

/// Datei, in der die Bestätigung des Betreibers auf den nächsten Lauf wartet.
pub(crate) fn confirmation_file(state_file: &Path) -> PathBuf {
    let mut name = state_file.file_name().unwrap_or_default().to_os_string();
    name.push(".bestaetigung");
    state_file.with_file_name(name)
}

/// Ein Lauf; blockiert. Der Fehler ist ein Text ohne Pfade und Inhalte.
async fn run_once(
    db: &Contextra,
    config: &SourceConfig,
    stop: &AtomicBool,
) -> Result<(SyncReport, u32), String> {
    let text = read_limited(&config.rights_file, MAX_RIGHTS_BYTES)
        .map_err(|e| format!("Rechtedatei: nicht lesbar: {}", e.kind()))?
        .ok_or("Rechtedatei: fehlt")?;
    let rights = Rights::parse(&text)?;
    let confirmation = confirmation_file(&config.state_file);
    let confirmed = read_limited(&confirmation, 128)
        .map_err(|e| format!("Bestätigung nicht lesbar: {}", e.kind()))?;
    let collection = CollectionName::try_new(config.collection.clone())
        .map_err(|_| "Collection-Name ungültig")?;
    let labels_for = |relative: &Path| rights.labels_for(relative);
    let report = sync_share(
        db,
        &collection,
        ShareSync {
            root: &config.root,
            labels_for: &labels_for,
            max_removals: config.max_removals,
            max_removal_percent: config.max_removal_percent,
            confirmed: confirmed.as_deref().map(str::trim),
            stop,
        },
    )
    .await
    .map_err(|e| format!("Abgleich gescheitert (Klasse {:?})", e.class()))?;
    // Eine Bestätigung gilt für genau einen vollständigen Lauf: Verbraucht oder überholt
    // verschwindet sie, sonst gälte sie bei derselben Menge noch einmal.
    if report.available && !report.aborted && confirmed.is_some() {
        let unchanged = read_limited(&confirmation, 128)
            .map_err(|e| format!("Bestätigung nicht lesbar: {}", e.kind()))?
            == confirmed;
        if unchanged {
            std::fs::remove_file(&confirmation)
                .map_err(|e| format!("Bestätigung nicht zu entfernen: {}", e.kind()))?;
        }
    }
    let unused = if report.available && !report.aborted {
        rights.unused()
    } else {
        0
    };
    Ok((report, unused))
}

/// Trägt das Ergebnis eines Laufs ein. Ohne Aussage über die Freigabe (Ausfall, Abbruch)
/// bleiben wartende Löschungen stehen.
fn record(state: &mut SourceState, result: Result<(SyncReport, u32), String>, now: u64) {
    state.running = false;
    state.last_run_unix_s = Some(now);
    let (report, unused) = match result {
        Ok(done) => done,
        Err(why) => {
            state.status = Status::Error;
            state.error = Some(why);
            return;
        }
    };
    state.error = report
        .error_class
        .map(|class| format!("Fehlschlag (Klasse {class:?})"));
    state.last = Counts::from(&report);
    if report.aborted {
        return;
    }
    if !report.available {
        state.status = Status::Unavailable;
        return;
    }
    state.unused_rules = unused;
    state.pending = report.pending.map(|p| Pending {
        count: p.count,
        token: p.token,
    });
    state.status = if state.pending.is_some() {
        Status::Pending
    } else if report.failed > 0 || report.unreadable > 0 || report.unclear > 0 {
        Status::Incomplete
    } else {
        Status::Ok
    };
    if state.status == Status::Ok {
        state.last_success_unix_s = Some(now);
    }
}

/// Takt einer Quelle, bis `stop` wahr wird. `cancel` hält einen laufenden Abgleich an.
pub(crate) async fn run(
    stores: Arc<Vec<Store>>,
    index: usize,
    clock: Arc<dyn Clock>,
    cancel: Arc<AtomicBool>,
    mut stop: watch::Receiver<bool>,
) {
    let Some(store) = stores.get(index) else {
        return;
    };
    let Some(source) = &store.source else {
        return;
    };
    let pause = Duration::from_millis(source.config.interval_ms);
    loop {
        if *stop.borrow() {
            return;
        }
        source.state.write().await.running = true;
        let db = Arc::clone(&store.db);
        let config = source.config.clone();
        let cancel = Arc::clone(&cancel);
        let handle = tokio::runtime::Handle::current();
        // Plattenprüfung und Dateizugriffe blockieren; nie auf dem Executor.
        let result =
            tokio::task::spawn_blocking(move || handle.block_on(run_once(&db, &config, &cancel)))
                .await
                .unwrap_or_else(|_| Err("Lauf abgebrochen".into()));
        let now = clock.now_unix_nanos() / 1_000_000_000;
        let mut state = source.state.write().await;
        record(&mut state, result, now);
        if let Some(why) = &state.error {
            tracing::error!(store = %store.name, "Abgleich: {why}");
        } else if state.degraded() {
            tracing::warn!(store = %store.name, status = ?state.status, "Abgleich unvollständig");
        }
        let file = source.config.state_file.clone();
        let text = serde_json::to_string(&*state);
        let saved = match text {
            Ok(text) => {
                tokio::task::spawn_blocking(move || replace_file_durably(&file, text.as_bytes()))
                    .await
                    .map_or_else(
                        |_| Err("abgebrochen".to_string()),
                        |r| r.map_err(|e| e.kind().to_string()),
                    )
            }
            Err(e) => Err(e.to_string()),
        };
        if let Err(why) = saved {
            tracing::error!(store = %store.name, "Abgleich: Stand nicht gespeichert: {why}");
            state.status = Status::Error;
            state.error = Some(format!("Stand nicht gespeichert: {why}"));
        }
        drop(state);
        tokio::select! {
            res = stop.changed() => if res.is_err() || *stop.borrow() {
                return;
            },
            () = tokio::time::sleep(pause) => {}
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn laengste_regel_gilt_und_ungenanntes_bleibt_ungenannt() {
        let rights = Rights::parse(
            "[[regel]]\npfad = \"a\"\nlabels = [\"weit\"]\n\
             [[regel]]\npfad = \"a/b\"\nlabels = [\"eng\"]\n",
        )
        .unwrap();
        let of = |p: &str| rights.labels_for(Path::new(p)).map(Vec::from_iter);
        assert_eq!(of("a/x.txt").unwrap(), ["weit"]);
        assert_eq!(of("a/b/x.txt").unwrap(), ["eng"]);
        assert_eq!(of("ab/x.txt"), None);
        assert_eq!(of("x.txt"), None);
        let alles = Rights::parse("[[regel]]\npfad = \".\"\nlabels = [\"alle\"]\n").unwrap();
        assert!(alles.labels_for(Path::new("tief/x.txt")).is_some());
    }

    #[test]
    fn fehlerhafte_rechtedatei_gilt_gar_nicht() {
        for text in [
            "",
            "regel = 1",
            "[[regel]]\npfad = \"a\"\nlabels = []\n",
            "[[regel]]\npfad = \"a\"\nlabels = [\" \"]\n",
            "[[regel]]\npfad = \"/a\"\nlabels = [\"x\"]\n",
            "[[regel]]\npfad = \"../a\"\nlabels = [\"x\"]\n",
            "[[regel]]\npfad = \"a\"\nlabel = [\"x\"]\n",
            "[[regel]]\npfad = \"a\"\nlabels = [\"contextra:gesperrt\"]\n",
            "[[regel]]\npfad = \"a\"\nlabels = [\"x\"]\n[[regel]]\npfad = \"a/\"\nlabels = [\"y\"]\n",
        ] {
            let err = Rights::parse(text).unwrap_err();
            assert!(err.starts_with("Rechtedatei"), "{text}: {err}");
        }
    }
}
