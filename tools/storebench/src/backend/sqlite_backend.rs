//! Backend B: `rusqlite` (bundled, FTS5, WAL, synchronous=FULL, Vektoren als BLOB).

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use contextra_text::{analyze, analyze_query, Analysis, AnalyzerConfig, Lang};
use contextra_types::ContextraError;
use rusqlite::{params, Connection, OpenFlags};

use super::{Backend, ChunkInput, SearchHit};

const DB_FILENAME: &str = "storebench.sqlite";

/// Backend B über `rusqlite` mit FTS5 auf demselben `contextra-text`-Analyzer.
pub struct SqliteBackend {
    db_path: PathBuf,
    writer: Mutex<Connection>,
    readers: Mutex<Vec<Connection>>,
    analyzer_cfg: AnalyzerConfig,
}

fn map_sql_err(e: rusqlite::Error) -> ContextraError {
    ContextraError::Internal(format!("sqlite: {e}").into())
}

/// Ergebnis eines `PRAGMA wal_checkpoint(TRUNCATE)`-Aufrufs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointOutcome {
    /// `0`, wenn kein anderer Leser/Schreiber den Checkpoint blockiert hat.
    pub busy: i64,
    /// Gesamtanzahl der Frames im WAL (negativ, wenn WAL nicht aktiv/fehlgeschlagen).
    pub log: i64,
    /// Anzahl der tatsächlich in die Haupt-DB übertragenen Frames.
    pub checkpointed: i64,
}

fn validate_checkpoint_outcome(
    busy: i64,
    log: i64,
    checkpointed: i64,
) -> Result<CheckpointOutcome, ContextraError> {
    if busy != 0 || log < 0 || checkpointed < 0 || checkpointed != log {
        return Err(ContextraError::Storage(
            format!(
                "sqlite wal_checkpoint(TRUNCATE) unvollstaendig: busy={busy}, log={log}, checkpointed={checkpointed}"
            )
            .into(),
        ));
    }
    Ok(CheckpointOutcome {
        busy,
        log,
        checkpointed,
    })
}

fn checkpoint_truncate(conn: &Connection) -> Result<CheckpointOutcome, ContextraError> {
    let (busy, log, checkpointed): (i64, i64, i64) = conn
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .map_err(map_sql_err)?;
    validate_checkpoint_outcome(busy, log, checkpointed)
}

fn configure_connection(conn: &Connection, read_only: bool) -> Result<(), ContextraError> {
    if !read_only {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA secure_delete = ON;",
        )
        .map_err(map_sql_err)?;
    }
    conn.busy_timeout(std::time::Duration::from_secs(30))
        .map_err(map_sql_err)?;
    Ok(())
}

fn encode_vector(vec: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes
}

fn decode_cosine(blob: &[u8], query: &[f32], query_norm: f64) -> Option<f64> {
    if blob.len() != query.len().saturating_mul(4) || query.is_empty() {
        return None;
    }
    let mut dot = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (chunk_bytes, &q) in blob.chunks_exact(4).zip(query.iter()) {
        let Ok(arr): Result<[u8; 4], _> = chunk_bytes.try_into() else {
            return None;
        };
        let val = f32::from_le_bytes(arr);
        let vf = f64::from(val);
        let qf = f64::from(q);
        dot += vf * qf;
        norm_b += vf * vf;
    }
    let denom = query_norm * norm_b.sqrt();
    if denom <= 1e-12 {
        Some(0.0)
    } else {
        Some(dot / denom)
    }
}

fn build_fts5_query(text: &str, cfg: &AnalyzerConfig) -> Result<Option<String>, ContextraError> {
    let terms = analyze_query(text, cfg)
        .map_err(|e| ContextraError::Internal(format!("text analyze_query: {e}").into()))?;
    if terms.is_empty() {
        return Ok(None);
    }
    let mut parts = Vec::with_capacity(terms.len());
    for t in terms {
        let escaped = t.as_str().replace('"', "\"\"");
        parts.push(format!("\"{escaped}\""));
    }
    Ok(Some(parts.join(" OR ")))
}

impl SqliteBackend {
    fn acquire_reader(&self) -> Result<Connection, ContextraError> {
        {
            let mut guard = self
                .readers
                .lock()
                .map_err(|_| ContextraError::Internal("sqlite reader pool poisoned".into()))?;
            if let Some(conn) = guard.pop() {
                return Ok(conn);
            }
        }
        let conn = Connection::open_with_flags(
            &self.db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(map_sql_err)?;
        configure_connection(&conn, true)?;
        Ok(conn)
    }

    fn clear_readers(&self) -> Result<(), ContextraError> {
        let mut guard = self
            .readers
            .lock()
            .map_err(|_| ContextraError::Internal("sqlite reader pool poisoned".into()))?;
        guard.clear();
        Ok(())
    }

    /// Führt gezielt ein `VACUUM` aus (z. B. am Phasenende oder nach Bedarf statt bei jeder
    /// Einzellöschung) und leert anschließend das WAL mit geprüfter Rückgabe.
    pub fn vacuum(&self) -> Result<CheckpointOutcome, ContextraError> {
        let writer = self
            .writer
            .lock()
            .map_err(|_| ContextraError::Internal("sqlite writer lock poisoned".into()))?;
        self.clear_readers()?;
        writer
            .execute_batch("PRAGMA secure_delete = ON; VACUUM;")
            .map_err(map_sql_err)?;
        checkpoint_truncate(&writer)
    }

    fn release_reader(&self, conn: Connection) {
        if let Ok(mut guard) = self.readers.lock() {
            guard.push(conn);
        }
    }

    fn search_fts(
        &self,
        conn: &Connection,
        fts_query: &str,
        k: usize,
    ) -> Result<Vec<SearchHit>, ContextraError> {
        let limit =
            i64::try_from(k).map_err(|_| ContextraError::InvalidInput("k overflow".into()))?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT c.doc_key, c.chunk_index, -bm25(chunks_fts) AS score
                 FROM chunks_fts
                 JOIN chunks c ON c.id = chunks_fts.rowid
                 WHERE chunks_fts MATCH ?1
                 ORDER BY bm25(chunks_fts) ASC
                 LIMIT ?2",
            )
            .map_err(map_sql_err)?;
        let rows = stmt
            .query_map(params![fts_query, limit], |row| {
                let doc_key: String = row.get(0)?;
                let chunk_index: u32 = row.get(1)?;
                let score: f64 = row.get(2)?;
                Ok(SearchHit {
                    doc_key,
                    chunk_index,
                    score,
                })
            })
            .map_err(map_sql_err)?;

        let mut hits = Vec::with_capacity(k);
        for r in rows {
            hits.push(r.map_err(map_sql_err)?);
        }
        Ok(hits)
    }

    fn search_vector(
        &self,
        conn: &Connection,
        query: &[f32],
        k: usize,
    ) -> Result<Vec<SearchHit>, ContextraError> {
        let query_norm = query
            .iter()
            .map(|&v| {
                let f = f64::from(v);
                f * f
            })
            .sum::<f64>()
            .sqrt();
        if query_norm <= 1e-12 {
            return Ok(Vec::new());
        }
        let mut stmt = conn
            .prepare_cached(
                "SELECT doc_key, chunk_index, vector FROM chunks WHERE vector IS NOT NULL",
            )
            .map_err(map_sql_err)?;
        let mut rows = stmt.query([]).map_err(map_sql_err)?;
        let mut scored: Vec<SearchHit> = Vec::new();
        while let Some(row) = rows.next().map_err(map_sql_err)? {
            let doc_key: String = row.get(0).map_err(map_sql_err)?;
            let chunk_index: u32 = row.get(1).map_err(map_sql_err)?;
            let blob: Vec<u8> = row.get(2).map_err(map_sql_err)?;
            if let Some(score) = decode_cosine(&blob, query, query_norm) {
                scored.push(SearchHit {
                    doc_key,
                    chunk_index,
                    score,
                });
            }
        }
        scored.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
        scored.truncate(k);
        Ok(scored)
    }
}

impl Backend for SqliteBackend {
    fn open(dir: &Path, _dim: u32) -> Result<Self, ContextraError> {
        std::fs::create_dir_all(dir)?;
        let db_path = dir.join(DB_FILENAME);
        let writer_conn = Connection::open(&db_path).map_err(map_sql_err)?;
        configure_connection(&writer_conn, false)?;
        writer_conn
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS chunks (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    doc_key TEXT NOT NULL,
                    chunk_index INTEGER NOT NULL,
                    raw_text TEXT NOT NULL,
                    tokenized_text TEXT NOT NULL,
                    vector BLOB
                );
                CREATE INDEX IF NOT EXISTS idx_chunks_doc_key ON chunks(doc_key);
                CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
                    tokenized_text,
                    content='chunks',
                    content_rowid='id',
                    tokenize='unicode61'
                );
                CREATE TRIGGER IF NOT EXISTS chunks_ai AFTER INSERT ON chunks BEGIN
                    INSERT INTO chunks_fts(rowid, tokenized_text) VALUES (new.id, new.tokenized_text);
                END;
                CREATE TRIGGER IF NOT EXISTS chunks_ad AFTER DELETE ON chunks BEGIN
                    INSERT INTO chunks_fts(chunks_fts, rowid, tokenized_text) VALUES ('delete', old.id, old.tokenized_text);
                END;
                INSERT INTO chunks_fts(chunks_fts, rank) VALUES('secure-delete', 1);",
            )
            .map_err(map_sql_err)?;

        let analyzer_cfg = AnalyzerConfig {
            lang: Lang::De,
            ..Default::default()
        };

        Ok(Self {
            db_path,
            writer: Mutex::new(writer_conn),
            readers: Mutex::new(Vec::new()),
            analyzer_cfg,
        })
    }

    fn insert_doc(&self, doc_key: &str, chunks: &[ChunkInput]) -> Result<(), ContextraError> {
        let mut analysis = Analysis::default();
        let mut tokenized = Vec::with_capacity(chunks.len());
        for c in chunks {
            analyze(&c.text, &self.analyzer_cfg, &mut analysis)
                .map_err(|e| ContextraError::Internal(format!("text analyze: {e}").into()))?;
            let joined = analysis
                .terms
                .iter()
                .map(|t| t.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            tokenized.push(joined);
        }

        let mut writer = self
            .writer
            .lock()
            .map_err(|_| ContextraError::Internal("sqlite writer lock poisoned".into()))?;
        let tx = writer.transaction().map_err(map_sql_err)?;
        tx.execute("DELETE FROM chunks WHERE doc_key = ?1", params![doc_key])
            .map_err(map_sql_err)?;
        {
            let mut ins = tx
                .prepare_cached(
                    "INSERT INTO chunks (doc_key, chunk_index, raw_text, tokenized_text, vector)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(map_sql_err)?;
            for (idx, (c, tok)) in chunks.iter().zip(tokenized.iter()).enumerate() {
                let chunk_index = u32::try_from(idx)
                    .map_err(|_| ContextraError::InvalidInput("chunk_index overflow".into()))?;
                let vec_blob = c.vector.as_deref().map(encode_vector);
                ins.execute(params![doc_key, chunk_index, c.text, tok, vec_blob])
                    .map_err(map_sql_err)?;
            }
        }
        tx.commit().map_err(map_sql_err)?;
        Ok(())
    }

    fn search(
        &self,
        text: Option<&str>,
        vector: Option<&[f32]>,
        k: usize,
    ) -> Result<Vec<SearchHit>, ContextraError> {
        if k == 0 {
            return Ok(Vec::new());
        }
        let conn = self.acquire_reader()?;
        let res = match (text, vector) {
            (Some(q), None) => match build_fts5_query(q, &self.analyzer_cfg)? {
                Some(fts_q) => self.search_fts(&conn, &fts_q, k),
                None => Ok(Vec::new()),
            },
            (None, Some(v)) => self.search_vector(&conn, v, k),
            (Some(q), Some(v)) => {
                let candidate_k = k.saturating_mul(4).max(40);
                let text_hits = match build_fts5_query(q, &self.analyzer_cfg)? {
                    Some(fts_q) => self.search_fts(&conn, &fts_q, candidate_k)?,
                    None => Vec::new(),
                };
                let vec_hits = self.search_vector(&conn, v, candidate_k)?;
                let mut rrf: BTreeMap<(String, u32), f64> = BTreeMap::new();
                for (rank, h) in text_hits.into_iter().enumerate() {
                    let score = 1.0 / (60.0 + (rank as f64) + 1.0);
                    *rrf.entry((h.doc_key, h.chunk_index)).or_insert(0.0) += score;
                }
                for (rank, h) in vec_hits.into_iter().enumerate() {
                    let score = 1.0 / (60.0 + (rank as f64) + 1.0);
                    *rrf.entry((h.doc_key, h.chunk_index)).or_insert(0.0) += score;
                }
                let mut fused: Vec<SearchHit> = rrf
                    .into_iter()
                    .map(|((doc_key, chunk_index), score)| SearchHit {
                        doc_key,
                        chunk_index,
                        score,
                    })
                    .collect();
                fused.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
                fused.truncate(k);
                Ok(fused)
            }
            (None, None) => Ok(Vec::new()),
        };
        self.release_reader(conn);
        res
    }

    fn delete_doc(&mut self, doc_key: &str) -> Result<(), ContextraError> {
        let mut writer = self
            .writer
            .lock()
            .map_err(|_| ContextraError::Internal("sqlite writer lock poisoned".into()))?;
        writer
            .execute_batch("PRAGMA secure_delete = ON;")
            .map_err(map_sql_err)?;
        let tx = writer.transaction().map_err(map_sql_err)?;
        tx.execute("DELETE FROM chunks WHERE doc_key = ?1", params![doc_key])
            .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
        // Gepoolte Reader schließen, damit `wal_checkpoint(TRUNCATE)` alle WAL-Frames abbauen kann.
        // Kein `VACUUM` je Einzellöschung (`B-1229`); gezieltes `VACUUM` erfolgt über `Self::vacuum`.
        self.clear_readers()?;
        checkpoint_truncate(&writer)?;
        Ok(())
    }

    fn compact_now(&self) -> Result<bool, ContextraError> {
        let writer = self
            .writer
            .lock()
            .map_err(|_| ContextraError::Internal("sqlite writer lock poisoned".into()))?;
        // FTS5-Segmente zusammenführen und WAL in die Hauptdatei überführen, ohne teures VACUUM.
        writer
            .execute_batch("INSERT INTO chunks_fts(chunks_fts) VALUES('optimize');")
            .map_err(map_sql_err)?;
        self.clear_readers()?;
        checkpoint_truncate(&writer)?;
        Ok(true)
    }

    fn close(self) -> Result<(), ContextraError> {
        self.clear_readers()?;
        let writer = self
            .writer
            .into_inner()
            .map_err(|_| ContextraError::Internal("sqlite writer lock poisoned".into()))?;
        writer.close().map_err(|(_, e)| map_sql_err(e))?;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod durability_tests {
    use super::*;

    /// Der Vergleich ist nur fair, wenn auch SQLite jeden Commit mit fsync abschließt.
    #[test]
    fn writer_laeuft_mit_wal_und_synchronous_full() {
        let dir = tempfile::tempdir().unwrap();
        let be = SqliteBackend::open(dir.path(), 4).unwrap();
        let conn = be.writer.lock().unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        let sync: i64 = conn
            .query_row("PRAGMA synchronous", [], |r| r.get(0))
            .unwrap();
        assert_eq!((mode.as_str(), sync), ("wal", 2));
    }

    fn count_marker_in_dir(dir: &Path, marker: &str) -> usize {
        let needles = [
            marker.as_bytes().to_vec(),
            marker.to_lowercase().into_bytes(),
        ];
        let mut hits = 0usize;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                let bytes = std::fs::read(&path).unwrap();
                for needle in &needles {
                    hits += bytes
                        .windows(needle.len())
                        .filter(|w| *w == needle.as_slice())
                        .count();
                }
            }
        }
        hits
    }

    #[test]
    fn b1229_fts5_hat_secure_delete_aktiv() {
        let dir = tempfile::tempdir().unwrap();
        let be = SqliteBackend::open(dir.path(), 4).unwrap();
        let conn = be.writer.lock().unwrap();
        let secure_delete: i64 = conn
            .query_row("PRAGMA secure_delete", [], |r| r.get(0))
            .unwrap();
        assert_eq!(secure_delete, 1, "PRAGMA secure_delete muss aktiv sein");
        let fts_secure: i64 = conn
            .query_row(
                "SELECT CAST(v AS INTEGER) FROM chunks_fts_config WHERE k = 'secure-delete'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            fts_secure, 1,
            "FTS5 secure-delete muss in chunks_fts_config aktiv sein"
        );
    }

    #[test]
    fn b1229_delete_doc_vermeidet_vacuum_pro_loeschung() {
        let dir = tempfile::tempdir().unwrap();
        let mut be = SqliteBackend::open(dir.path(), 4).unwrap();
        let payload = "Hintergrundtext fuer SQLite-Freelist-Test. ".repeat(40);
        for i in 0..80 {
            be.insert_doc(
                &format!("doc-{i}"),
                &[ChunkInput {
                    text: format!("{payload} nummer{i}"),
                    vector: Some(vec![1.0, 0.0, 0.0, 0.0]),
                }],
            )
            .unwrap();
        }
        // WAL in Hauptdatei uebertragen
        {
            let conn = be.writer.lock().unwrap();
            let _: (i64, i64, i64) = conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .unwrap();
        }
        for i in 0..40 {
            be.delete_doc(&format!("doc-{i}")).unwrap();
        }
        let freelist_after_delete: i64 = be
            .writer
            .lock()
            .unwrap()
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap();
        assert!(
            freelist_after_delete > 0,
            "delete_doc darf kein VACUUM je Einzelloeschung ausfuehren (freelist_count={freelist_after_delete})"
        );

        // Gezieltes VACUUM am Phasenende gibt die Freelist wieder frei.
        let ckpt = be.vacuum().unwrap();
        assert_eq!(ckpt.busy, 0);
        let freelist_after_vacuum: i64 = be
            .writer
            .lock()
            .unwrap()
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            freelist_after_vacuum, 0,
            "gezieltes vacuum() muss die Freelist abbauen"
        );
    }

    #[test]
    fn b1229_checkpoint_validierung_weist_unvollstaendige_werte_ab() {
        assert_eq!(
            validate_checkpoint_outcome(0, 0, 0).unwrap(),
            CheckpointOutcome {
                busy: 0,
                log: 0,
                checkpointed: 0
            }
        );
        assert_eq!(
            validate_checkpoint_outcome(0, 12, 12).unwrap(),
            CheckpointOutcome {
                busy: 0,
                log: 12,
                checkpointed: 12
            }
        );
        assert!(validate_checkpoint_outcome(1, 12, 12).is_err());
        assert!(validate_checkpoint_outcome(0, 12, 8).is_err());
        assert!(validate_checkpoint_outcome(0, -1, -1).is_err());
    }

    #[test]
    fn b1229_fts5_loeschkanarie_verschwindet_vollstaendig() {
        let dir = tempfile::tempdir().unwrap();
        let canary_v1 = "Altfassung9Kp3Xm7Rt2";
        let canary_v2 = "Neufassung6Bw2Jn8Cg4";
        let control = "Kontrollmarke5Fq9Zr1Wb";
        {
            let be = SqliteBackend::open(dir.path(), 4).unwrap();
            for i in 0..200 {
                be.insert_doc(
                    &format!("bg-{i}"),
                    &[ChunkInput {
                        text: format!(
                            "Hintergrunddokument {i} ueber Bestandsgebaeude und Waermepumpen."
                        ),
                        vector: Some(vec![0.1, 0.2, 0.3, 0.4]),
                    }],
                )
                .unwrap();
            }
            be.insert_doc(
                "canary-doc",
                &[ChunkInput {
                    text: format!("Vertraulich {canary_v1} erste Fassung."),
                    vector: Some(vec![1.0, 0.0, 0.0, 0.0]),
                }],
            )
            .unwrap();
            be.insert_doc(
                "canary-doc",
                &[ChunkInput {
                    text: format!("Vertraulich {canary_v2} zweite Fassung."),
                    vector: Some(vec![0.0, 1.0, 0.0, 0.0]),
                }],
            )
            .unwrap();
            be.insert_doc(
                "control-doc",
                &[ChunkInput {
                    text: format!("Bleibender Eintrag {control} zur Positivkontrolle."),
                    vector: Some(vec![0.0, 0.0, 1.0, 0.0]),
                }],
            )
            .unwrap();
            be.close().unwrap();
        }

        // Positivkontrolle vor dem Loeschen
        assert!(
            count_marker_in_dir(dir.path(), canary_v2) > 0,
            "Kanarie v2 muss vor dem Loeschen auf der Platte stehen"
        );
        assert!(
            count_marker_in_dir(dir.path(), control) > 0,
            "Kontrolle muss vor dem Loeschen auf der Platte stehen"
        );

        {
            let mut be = SqliteBackend::open(dir.path(), 4).unwrap();
            be.delete_doc("canary-doc").unwrap();
            be.close().unwrap();
        }

        assert_eq!(
            count_marker_in_dir(dir.path(), canary_v1),
            0,
            "Kanarie v1 darf nach Loeschung nicht mehr auf der Platte liegen"
        );
        assert_eq!(
            count_marker_in_dir(dir.path(), canary_v2),
            0,
            "Kanarie v2 darf nach Loeschung nicht mehr auf der Platte liegen"
        );
        assert!(
            count_marker_in_dir(dir.path(), control) > 0,
            "Kontrolle muss erhalten bleiben"
        );

        // Nach Neustart darf FTS5 weder Fassung 1 noch Fassung 2 finden, wohl aber die Kontrolle.
        let be = SqliteBackend::open(dir.path(), 4).unwrap();
        assert!(be.search(Some(canary_v1), None, 5).unwrap().is_empty());
        assert!(be.search(Some(canary_v2), None, 5).unwrap().is_empty());
        let ctrl_hits = be.search(Some(control), None, 5).unwrap();
        assert_eq!(ctrl_hits.len(), 1);
        assert_eq!(ctrl_hits[0].doc_key, "control-doc");
        be.close().unwrap();
    }

    #[test]
    fn b1229_wal_checkpoint_meldet_fehler_bei_blockiertem_reader() {
        let dir = tempfile::tempdir().unwrap();
        let mut be = SqliteBackend::open(dir.path(), 4).unwrap();
        be.writer
            .lock()
            .unwrap()
            .busy_timeout(std::time::Duration::from_millis(50))
            .unwrap();
        be.insert_doc(
            "canary-doc",
            &[ChunkInput {
                text: "BlockierteKanarie8Xy2Zq".to_string(),
                vector: Some(vec![1.0, 0.0, 0.0, 0.0]),
            }],
        )
        .unwrap();

        // Externe Lesetransaktion blockiert wal_checkpoint(TRUNCATE).
        let blocker = Connection::open_with_flags(
            dir.path().join(DB_FILENAME),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        blocker.execute_batch("BEGIN DEFERRED;").unwrap();
        let _cnt: i64 = blocker
            .query_row("SELECT count(*) FROM chunks", [], |r| r.get(0))
            .unwrap();

        let err = be.delete_doc("canary-doc").unwrap_err();
        assert!(
            err.to_string().contains("wal_checkpoint") || err.to_string().contains("busy"),
            "erwartet Fehler wegen blockiertem wal_checkpoint, erhielt: {err}"
        );

        drop(blocker);
        // Nach Freigabe des Readers muss erneutes Loeschen / Checkpoint gelingen.
        be.delete_doc("canary-doc").unwrap();
        be.close().unwrap();
        assert_eq!(
            count_marker_in_dir(dir.path(), "BlockierteKanarie8Xy2Zq"),
            0
        );
    }
}
