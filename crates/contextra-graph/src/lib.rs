//! Zeitlich gültige Kanten mit begrenzter Traversierung und PageRank, rein im
//! Arbeitsspeicher (`D-248`, `B-1237`).
//!
//! Die Crate speichert nichts auf der Platte. Die dauerhaften Kanten sind die Relationen
//! in den Chunk-Datensätzen des Kerns (`D-202`); die Fassade lädt daraus je Abfrage einen
//! begrenzten Ausschnitt und verwirft ihn danach. Löschen, ACL und Neustart gelten damit
//! wie für den Chunk.
//!
//! Ein [`TemporalGraph`] ist **ein** Sichtbereich (ein Mandant, eine Collection, ein Leser).
//! Wer ihn länger hält, muss Gelöschtes mit [`TemporalGraph::remove_sources`] entfernen.
//! Freigegebener Speicher wird nicht genullt.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use contextra_types::{ContextraError, DocKey};

/// Harte Obergrenze für [`GraphConfig::max_nodes`].
pub const MAX_NODES_LIMIT: usize = 1 << 20;
/// Harte Obergrenze für [`GraphConfig::max_edges`].
pub const MAX_EDGES_LIMIT: usize = 1 << 20;
/// Harte Obergrenze für [`GraphConfig::max_depth`].
pub const MAX_DEPTH_LIMIT: usize = 16;
/// Harte Obergrenze für [`GraphConfig::max_results`].
pub const MAX_RESULTS_LIMIT: usize = 10_000;
/// Harte Obergrenze für [`GraphConfig::pagerank_iterations`].
pub const MAX_ITERATIONS_LIMIT: usize = 100;
/// Höchstzahl der Mitglieder einer Kante (wie der Kern).
pub const MAX_MEMBERS: usize = 64;
/// Höchstlänge von Entitätsnamen und Labels in Byte (wie der Kern).
pub const MAX_NAME_BYTES: usize = 512;

/// Grenzen eines Graphen. Ungültige Werte werden abgelehnt, nichts wird geklemmt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphConfig {
    /// Obergrenze der gehaltenen Entitäten.
    pub max_nodes: usize,
    /// Obergrenze der gehaltenen Kanten.
    pub max_edges: usize,
    /// Obergrenze der Schritte ab den Startentitäten.
    pub max_depth: usize,
    /// Obergrenze der gelieferten Treffer.
    pub max_results: usize,
    /// Iterationen des PageRank.
    pub pagerank_iterations: usize,
    /// Dämpfung des PageRank in Promille, `1..=999`.
    pub damping_permille: u16,
}

impl Default for GraphConfig {
    fn default() -> Self {
        Self {
            max_nodes: 10_000,
            max_edges: 50_000,
            max_depth: 3,
            max_results: 100,
            pagerank_iterations: 20,
            damping_permille: 850,
        }
    }
}

impl GraphConfig {
    /// Prüft alle Grenzen.
    ///
    /// # Errors
    /// `InvalidInput` mit dem Namen des ersten ungültigen Felds.
    pub fn validate(&self) -> Result<(), ContextraError> {
        let checks = [
            ("max_nodes", self.max_nodes, MAX_NODES_LIMIT),
            ("max_edges", self.max_edges, MAX_EDGES_LIMIT),
            ("max_depth", self.max_depth, MAX_DEPTH_LIMIT),
            ("max_results", self.max_results, MAX_RESULTS_LIMIT),
            (
                "pagerank_iterations",
                self.pagerank_iterations,
                MAX_ITERATIONS_LIMIT,
            ),
            ("damping_permille", usize::from(self.damping_permille), 999),
        ];
        match checks.iter().find(|(_, v, max)| *v == 0 || v > max) {
            Some((field, v, max)) => Err(ContextraError::invalid_input(format!(
                "GraphConfig::{field} = {v}, erlaubt 1..={max}"
            ))),
            None => Ok(()),
        }
    }
}

/// Kante zwischen mindestens zwei Entitäten mit Gültigkeitszeitraum `[von, bis)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edge {
    /// Art der Beziehung.
    pub label: String,
    /// Entitäten; bei `directed` ist das erste Mitglied die Quelle.
    pub members: Vec<String>,
    /// Nur vom ersten Mitglied aus begehbar.
    pub directed: bool,
    /// Gewicht in Promille, `1..=1000`.
    pub weight_permille: u16,
    /// Beginn der Gültigkeit; `None`: seit jeher.
    pub valid_from_ms: Option<u64>,
    /// Ende der Gültigkeit (ausschließlich); `None`: unbegrenzt.
    pub valid_to_ms: Option<u64>,
    /// Dokument, das die Kante belegt.
    pub doc_key: DocKey,
    /// Belegender Chunk.
    pub chunk_index: u32,
}

impl Edge {
    /// Gilt die Kante zum Zeitpunkt `at`? `None` schränkt nicht ein.
    #[must_use]
    pub fn valid_at(&self, at: Option<u64>) -> bool {
        at.is_none_or(|t| {
            self.valid_from_ms.is_none_or(|from| from <= t)
                && self.valid_to_ms.is_none_or(|to| t < to)
        })
    }

    /// Darf die Kante von `entity` aus begangen werden?
    fn leaves(&self, entity: &str) -> bool {
        !self.directed || self.members.first().is_some_and(|m| m == entity)
    }

    fn validate(&self) -> Result<(), ContextraError> {
        let name_ok = |s: &str| !s.is_empty() && s.len() <= MAX_NAME_BYTES;
        let distinct: BTreeSet<&String> = self.members.iter().collect();
        let valid = name_ok(&self.label)
            && (2..=MAX_MEMBERS).contains(&self.members.len())
            && distinct.len() == self.members.len()
            && self.members.iter().all(|m| name_ok(m))
            && (1..=1000).contains(&self.weight_permille)
            && !matches!((self.valid_from_ms, self.valid_to_ms), (Some(a), Some(b)) if a >= b);
        if valid {
            Ok(())
        } else {
            Err(ContextraError::invalid_input(
                "Kante verletzt Mitglieder-, Namens-, Gewichts- oder Zeitgrenzen",
            ))
        }
    }
}

/// Ausgang von [`TemporalGraph::insert`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Inserted {
    /// Aufgenommen.
    Added,
    /// Dieselbe Kante war schon da.
    Duplicate,
    /// Knoten- oder Kantengrenze erreicht, nicht aufgenommen.
    Full,
}

/// Erreichte Entität samt der Kante, über die sie zuerst erreicht wurde.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reached {
    /// Erreichte Entität.
    pub entity: String,
    /// Vorgänger.
    pub from: String,
    /// Schritte ab einer Startentität, ab 1.
    pub depth: usize,
    /// Benutzte Kante mit Beleg.
    pub edge: Arc<Edge>,
}

/// Ergebnis von [`TemporalGraph::traverse`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Traversal {
    /// Treffer, nach Tiefe und dann deterministisch geordnet.
    pub hits: Vec<Reached>,
    /// Eine Knoten-, Kanten- oder Ergebnisgrenze hat etwas abgeschnitten.
    pub truncated: bool,
}

/// Ergebnis von [`TemporalGraph::pagerank`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ranking {
    /// Entitäten mit Rang, absteigend.
    pub scores: Vec<(String, f64)>,
    /// Eine Knoten-, Kanten- oder Ergebnisgrenze hat etwas abgeschnitten.
    pub truncated: bool,
}

/// Begrenzter Graph zeitlich gültiger Kanten.
#[derive(Debug, Clone)]
pub struct TemporalGraph {
    config: GraphConfig,
    /// Jede Kante hängt an jedem ihrer Mitglieder.
    nodes: BTreeMap<String, BTreeSet<Arc<Edge>>>,
    edges: usize,
    truncated: bool,
}

impl TemporalGraph {
    /// Leerer Graph.
    ///
    /// # Errors
    /// `InvalidInput` bei ungültiger Konfiguration.
    pub fn new(config: GraphConfig) -> Result<Self, ContextraError> {
        config.validate()?;
        Ok(Self {
            config,
            nodes: BTreeMap::new(),
            edges: 0,
            truncated: false,
        })
    }

    /// Lädt den Ausschnitt bis `max_depth` Schritte um `starts`. `fetch(entity, limit)`
    /// liefert höchstens `limit` Kanten, an denen `entity` beteiligt ist. Was über die
    /// Grenzen geht, fehlt und setzt `truncated`.
    ///
    /// # Errors
    /// `InvalidInput` bei ungültiger Konfiguration, zu vielen Startentitäten oder einer
    /// ungültigen Kante.
    pub fn load(
        config: GraphConfig,
        starts: &BTreeSet<String>,
        mut fetch: impl FnMut(&str, usize) -> Vec<Edge>,
    ) -> Result<Self, ContextraError> {
        let mut graph = Self::new(config)?;
        graph.check_starts(starts)?;
        let mut seen = starts.clone();
        let mut frontier = starts.clone();
        for _ in 0..config.max_depth {
            let mut next = BTreeSet::new();
            for entity in &frontier {
                // Eine Kante mehr als erlaubt zeigt das Abschneiden an.
                let limit = config.max_edges.saturating_add(1);
                let edges = fetch(entity, limit);
                graph.truncated |= edges.len() >= limit;
                for edge in edges {
                    let leaves = edge.leaves(entity);
                    let members = edge.members.clone();
                    if graph.insert(edge)? != Inserted::Full && leaves {
                        next.extend(members.into_iter().filter(|m| seen.insert(m.clone())));
                    }
                }
            }
            frontier = next;
        }
        Ok(graph)
    }

    fn check_starts(&self, starts: &BTreeSet<String>) -> Result<(), ContextraError> {
        if starts.len() > self.config.max_nodes {
            return Err(ContextraError::invalid_input(format!(
                "{} Startentitäten, erlaubt {}",
                starts.len(),
                self.config.max_nodes
            )));
        }
        Ok(())
    }

    /// Nimmt eine Kante auf.
    ///
    /// # Errors
    /// `InvalidInput` bei ungültiger Kante.
    pub fn insert(&mut self, edge: Edge) -> Result<Inserted, ContextraError> {
        edge.validate()?;
        let first = edge.members.first().and_then(|m| self.nodes.get(m));
        if first.is_some_and(|set| set.contains(&edge)) {
            return Ok(Inserted::Duplicate);
        }
        let new_nodes = edge
            .members
            .iter()
            .filter(|m| !self.nodes.contains_key(*m))
            .count();
        if self.edges >= self.config.max_edges
            || self.nodes.len().saturating_add(new_nodes) > self.config.max_nodes
        {
            self.truncated = true;
            return Ok(Inserted::Full);
        }
        let edge = Arc::new(edge);
        for member in &edge.members {
            self.nodes
                .entry(member.clone())
                .or_default()
                .insert(Arc::clone(&edge));
        }
        self.edges = self.edges.saturating_add(1);
        Ok(Inserted::Added)
    }

    /// Entfernt alle Kanten, deren Beleg `gone` erfüllt, und Entitäten ohne Kante. Liefert
    /// die Zahl der entfernten Kanten.
    pub fn remove_sources(&mut self, mut gone: impl FnMut(&DocKey) -> bool) -> usize {
        let mut removed = 0usize;
        self.nodes.retain(|entity, edges| {
            edges.retain(|edge| {
                let drop = gone(&edge.doc_key);
                // Jede Kante zählt nur an ihrem ersten Mitglied.
                if drop && edge.members.first() == Some(entity) {
                    removed = removed.saturating_add(1);
                }
                !drop
            });
            !edges.is_empty()
        });
        self.edges = self.edges.saturating_sub(removed);
        removed
    }

    /// Zahl der Entitäten.
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Zahl der Kanten.
    #[must_use]
    pub fn edge_count(&self) -> usize {
        self.edges
    }

    /// Breitensuche ab `starts` über die zum Zeitpunkt `at` gültigen Kanten.
    ///
    /// # Errors
    /// `InvalidInput` bei zu vielen Startentitäten.
    pub fn traverse(
        &self,
        starts: &BTreeSet<String>,
        at: Option<u64>,
    ) -> Result<Traversal, ContextraError> {
        self.check_starts(starts)?;
        let mut out = Traversal {
            hits: Vec::new(),
            truncated: self.truncated,
        };
        let mut seen: BTreeSet<&str> = starts.iter().map(String::as_str).collect();
        let mut frontier = seen.clone();
        for depth in 1..=self.config.max_depth {
            let mut next = BTreeSet::new();
            for from in frontier {
                let edges = self.nodes.get(from).into_iter().flatten();
                for edge in edges.filter(|e| e.valid_at(at) && e.leaves(from)) {
                    for member in &edge.members {
                        if !seen.insert(member) {
                            continue;
                        }
                        if out.hits.len() >= self.config.max_results {
                            out.truncated = true;
                            return Ok(out);
                        }
                        next.insert(member.as_str());
                        out.hits.push(Reached {
                            entity: member.clone(),
                            from: from.to_string(),
                            depth,
                            edge: Arc::clone(edge),
                        });
                    }
                }
            }
            frontier = next;
        }
        Ok(out)
    }

    /// Personalisierter PageRank ab `seeds` über die zum Zeitpunkt `at` gültigen Kanten;
    /// leere `seeds` verteilen gleichmäßig. Kein Seed im Graphen: leeres Ergebnis.
    ///
    /// # Errors
    /// `InvalidInput` bei zu vielen Startentitäten.
    pub fn pagerank(
        &self,
        seeds: &BTreeSet<String>,
        at: Option<u64>,
    ) -> Result<Ranking, ContextraError> {
        self.check_starts(seeds)?;
        let ids: BTreeMap<&str, usize> = self.nodes.keys().map(String::as_str).zip(0..).collect();
        let wanted = |name: &str| seeds.is_empty() || seeds.contains(name);
        let count = ids.keys().filter(|n| wanted(n)).count();
        let mut out = Ranking {
            scores: Vec::new(),
            truncated: self.truncated,
        };
        if count == 0 {
            return Ok(out);
        }
        let start: Vec<f64> = ids
            .keys()
            .map(|n| if wanted(n) { 1.0 / count as f64 } else { 0.0 })
            .collect();
        // Jede Kante einmal: unter ihrem ersten Mitglied.
        let edges: Vec<(Vec<usize>, bool, f64)> = self
            .nodes
            .iter()
            .flat_map(|(name, set)| set.iter().filter(move |e| e.members.first() == Some(name)))
            .filter(|e| e.valid_at(at))
            .map(|e| {
                let members = e.members.iter().filter_map(|m| ids.get(m.as_str()));
                let share = f64::from(e.weight_permille) / (e.members.len() - 1) as f64;
                (members.copied().collect(), e.directed, share)
            })
            .collect();
        let mut weight = vec![0.0f64; ids.len()];
        for (members, directed, share) in &edges {
            let others = (members.len() - 1) as f64;
            for &from in members.iter().take(sources(*directed, members.len())) {
                add(&mut weight, from, share * others);
            }
        }
        let damping = f64::from(self.config.damping_permille) / 1000.0;
        let mut rank = start.clone();
        for _ in 0..self.config.pagerank_iterations {
            let dangling: f64 = rank
                .iter()
                .zip(&weight)
                .filter(|(_, w)| **w == 0.0)
                .map(|(r, _)| r)
                .sum();
            let mut next: Vec<f64> = start
                .iter()
                .map(|s| s * (1.0 - damping + damping * dangling))
                .collect();
            for (members, directed, share) in &edges {
                let flow = |from: usize| match (rank.get(from), weight.get(from)) {
                    (Some(r), Some(w)) if *w > 0.0 => damping * r * share / w,
                    _ => 0.0,
                };
                let n = sources(*directed, members.len());
                let total: f64 = members.iter().take(n).map(|&m| flow(m)).sum();
                for (position, &to) in members.iter().enumerate() {
                    let own = if position < n { flow(to) } else { 0.0 };
                    add(&mut next, to, total - own);
                }
            }
            rank = next;
        }
        out.scores = ids.keys().map(|n| (*n).to_string()).zip(rank).collect();
        out.scores
            .sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out.truncated |= out.scores.len() > self.config.max_results;
        out.scores.truncate(self.config.max_results);
        Ok(out)
    }
}

/// Zahl der Mitglieder, von denen aus die Kante begehbar ist.
fn sources(directed: bool, members: usize) -> usize {
    if directed {
        1
    } else {
        members
    }
}

fn add(values: &mut [f64], index: usize, amount: f64) {
    if let Some(v) = values.get_mut(index) {
        *v += amount;
    }
}
