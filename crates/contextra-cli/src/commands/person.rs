//! `contextra person` (`B-766`): Personensuche und Auskunft. Löschen und Hold gehen danach
//! über `erase` und `hold` mit den bestätigten Quellen.
//!
//! Suchbegriffe werden weder protokolliert noch in Fehlermeldungen wiederholt.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use contextra::{
    MetadataScalar, PersonExport, PersonField, PersonQuery, PersonSearchReport,
    DEFAULT_PERSON_HITS, PERSON_SEARCH_NOT_COVERED,
};
use serde_json::{json, Value};

use super::{
    apply_close_error, check_output_path, collection_name, enforce_deadline, finish_db_preserving,
    open_db, require_data_dir, settle, write_output, EXIT_DEGRADED,
};
use crate::error::CliError;
use crate::output::{printable, to_json};
use crate::{config, DEFAULT_COLLECTION, USAGE};

/// Was `contextra person` tun soll.
#[derive(Debug, PartialEq, Eq)]
pub enum PersonAction {
    /// Trefferliste über alle Collections.
    Search {
        /// Merkmale der Person; `Debug` nennt nur die Anzahl.
        query: PersonQuery,
        /// Höchstzahl der Treffer-Dokumente.
        max_hits: usize,
    },
    /// Auskunft zu bestätigten Quellen.
    Export {
        /// Bestätigte Quellen.
        sources: Vec<String>,
        /// Collection der Quellen.
        collection: String,
        /// Zieldatei außerhalb des Datenverzeichnisses.
        out: PathBuf,
    },
}

/// Argumente von `contextra person`.
#[derive(Debug, PartialEq, Eq)]
pub struct PersonArgs {
    /// Aktion.
    pub action: PersonAction,
    /// Datenverzeichnis.
    pub data_dir: Option<PathBuf>,
    /// Optionales Betriebsprofil.
    pub profile: Option<String>,
    /// Ausgabe als JSON.
    pub json: bool,
}

pub(crate) fn parse(
    mut args: impl Iterator<Item = OsString>,
    profile: Option<String>,
) -> Result<PersonArgs, &'static str> {
    let text = |v: Option<OsString>| v.ok_or(USAGE)?.into_string().map_err(|_| USAGE);
    let sub = text(args.next())?;
    let (mut data_dir, mut json) = (None, false);
    let mut query = PersonQuery::default();
    let mut max_hits = DEFAULT_PERSON_HITS;
    let mut sources = Vec::new();
    let mut collection = DEFAULT_COLLECTION.to_string();
    let mut out = None;
    let search = match sub.as_str() {
        "search" => true,
        "export" => false,
        _ => return Err(USAGE),
    };
    while let Some(arg) = args.next() {
        let arg = arg.into_string().map_err(|_| USAGE)?;
        match arg.as_str() {
            "--data-dir" => data_dir = Some(args.next().ok_or(USAGE)?.into()),
            "--json" => json = true,
            "--name" if search => query.names.push(text(args.next())?),
            "--email" if search => query.emails.push(text(args.next())?),
            "--id" if search => query.identifiers.push(text(args.next())?),
            "--max-hits" if search => {
                max_hits = text(args.next())?.parse().map_err(|_| USAGE)?;
            }
            "--collection" if !search => collection = text(args.next())?,
            "--out" if !search => out = Some(args.next().ok_or(USAGE)?.into()),
            _ if !search && !arg.starts_with('-') => sources.push(arg),
            _ => return Err(USAGE),
        }
    }
    let action = if search {
        if query == PersonQuery::default() || max_hits == 0 {
            return Err(USAGE);
        }
        PersonAction::Search { query, max_hits }
    } else {
        if sources.is_empty() {
            return Err(USAGE);
        }
        PersonAction::Export {
            sources,
            collection,
            out: out.ok_or(USAGE)?,
        }
    };
    Ok(PersonArgs {
        action,
        data_dir,
        profile,
        json,
    })
}

/// Führt `contextra person` aus. Exit `6`, wenn das Ergebnis abgeschnitten ist oder etwas
/// nicht gelesen werden konnte.
///
/// # Errors
/// Exit 2 bei unbrauchbaren Suchbegriffen oder Zielpfad, 3 bei fehlendem Datenverzeichnis
/// oder unbekannter Collection, sonst Store-Fehler.
pub async fn person(
    data_dir: &Path,
    args: PersonArgs,
    env: &BTreeMap<String, String>,
) -> Result<(String, u8), CliError> {
    let profile = config::resolve_profile(args.profile.as_deref(), env)?;
    require_data_dir(data_dir)?;
    match args.action {
        PersonAction::Search { query, max_hits } => {
            let db = open_db(data_dir, None, profile, env).await?;
            let result = contextra::find_person(&db, &query, max_hits).await;
            enforce_deadline(&db, profile).await;
            let (report, close_err) = finish_db_preserving(db, result).await?;
            let code = exit_for(report.truncated_or_unreadable());
            apply_close_error(format_search(&report, args.json)?, code, close_err)
        }
        PersonAction::Export {
            sources,
            collection,
            out,
        } => {
            let collection = collection_name(&collection)?;
            check_output_path("--out", &out, data_dir, env)?;
            let db = open_db(data_dir, None, profile, env).await?;
            let result = contextra::export_sources(&db, &collection, &sources).await;
            enforce_deadline(&db, profile).await;
            let (export, close_err) = finish_db_preserving(db, result).await?;
            let content = to_json(&export_json(collection.as_str(), &export))?;
            let written = write_output("Auskunft", &out, content.as_bytes());
            let code = exit_for(!export.not_exported.is_empty());
            settle(format_export(&export, args.json)?, code, close_err, written)
        }
    }
}

const fn exit_for(incomplete: bool) -> u8 {
    if incomplete {
        EXIT_DEGRADED
    } else {
        0
    }
}

fn field_label(field: &PersonField) -> String {
    match field {
        PersonField::Text {
            chunk_index,
            section_id,
        } => format!("text[{chunk_index}] {section_id}"),
        PersonField::Metadata { chunk_index, key } => format!("metadaten[{chunk_index}] {key}"),
        PersonField::Source => "quelle".to_string(),
        PersonField::Key => "schluessel".to_string(),
    }
}

fn format_search(report: &PersonSearchReport, as_json: bool) -> Result<String, CliError> {
    if as_json {
        let hits: Vec<Value> = report
            .hits
            .iter()
            .map(|h| {
                let locations: Vec<Value> = h
                    .locations
                    .iter()
                    .map(|l| {
                        json!({
                            "field": field_label(&l.field),
                            "kind": l.kind.label(),
                            "excerpt": l.excerpt,
                        })
                    })
                    .collect();
                json!({
                    "collection": h.collection.as_str(),
                    "source": h.source,
                    "kind": h.kind.label(),
                    "locations": locations,
                    "locations_omitted": h.locations_omitted,
                })
            })
            .collect();
        let unreadable: Vec<Value> = report
            .unreadable
            .iter()
            .map(|u| {
                json!({
                    "collection": u.collection.as_str(),
                    "source": u.source,
                    "reason": u.reason,
                })
            })
            .collect();
        return to_json(&json!({
            "complete": false,
            "hits": hits,
            "hits_omitted": report.hits_omitted,
            "documents_searched": report.documents_searched,
            "collections_searched": report.collections_searched,
            "unreadable": unreadable,
            "unreadable_omitted": report.unreadable_omitted,
            "retired_records_not_searched": report.retired_records,
            "not_searched": PERSON_SEARCH_NOT_COVERED,
        }));
    }
    let mut out = String::new();
    // In eine `String` schreiben scheitert nicht; der Fehlerweg bleibt trotzdem erhalten.
    write_search(&mut out, report)
        .map_err(|e| CliError::internal(format!("Ausgabe: {e}"), "Ausgabe prüfen".into()))?;
    Ok(printable(&out))
}

fn write_search(out: &mut String, report: &PersonSearchReport) -> std::fmt::Result {
    for (rank, hit) in report.hits.iter().enumerate() {
        writeln!(
            out,
            "{}. [{}] {} (Collection {})",
            rank + 1,
            hit.kind.label(),
            hit.source,
            hit.collection.as_str()
        )?;
        for location in &hit.locations {
            writeln!(
                out,
                "     {} {}: {}",
                location.kind.label(),
                field_label(&location.field),
                location.excerpt.replace(['\n', '\r'], " ")
            )?;
        }
        if hit.locations_omitted > 0 {
            writeln!(out, "     weitere Fundstellen: {}", hit.locations_omitted)?;
        }
    }
    writeln!(
        out,
        "Treffer: {} Dokumente, durchsucht: {} Dokumente in {} Collections",
        report.hits.len(),
        report.documents_searched,
        report.collections_searched
    )?;
    if report.hits_omitted > 0 {
        writeln!(
            out,
            "ABGESCHNITTEN: {} weitere Dokumente mit Treffern (--max-hits erhöhen)",
            report.hits_omitted
        )?;
    }
    for u in &report.unreadable {
        writeln!(
            out,
            "NICHT LESBAR: {} {}: {}",
            u.collection.as_str(),
            u.source.as_deref().unwrap_or("(ganze Collection)"),
            u.reason
        )?;
    }
    if report.unreadable_omitted > 0 {
        writeln!(out, "weitere nicht lesbar: {}", report.unreadable_omitted)?;
    }
    writeln!(
        out,
        "Keine Vollständigkeitszusage. Nicht durchsucht ({} ausgeblendete Datensätze gespeichert):",
        report.retired_records
    )?;
    for item in PERSON_SEARCH_NOT_COVERED {
        writeln!(out, "  - {item}")?;
    }
    writeln!(
        out,
        "Nach der Prüfung: person export, erase oder hold set mit <QUELLE> und --collection."
    )
}

fn export_json(collection: &str, export: &PersonExport) -> Value {
    let documents: Vec<Value> = export
        .documents
        .iter()
        .map(|d| {
            let chunks: Vec<Value> = d
                .chunks
                .iter()
                .map(|c| {
                    let metadata: serde_json::Map<String, Value> = c
                        .metadata
                        .iter()
                        .map(|(k, v)| {
                            let v = match v {
                                MetadataScalar::Null => Value::Null,
                                MetadataScalar::Bool(b) => (*b).into(),
                                MetadataScalar::Int(i) => (*i).into(),
                                MetadataScalar::FloatBits(bits) => f64::from_bits(*bits).into(),
                                MetadataScalar::Str(s) => s.clone().into(),
                            };
                            (k.clone(), v)
                        })
                        .collect();
                    json!({
                        "chunk_index": c.chunk_index,
                        "section_id": c.section_id,
                        "text": c.text,
                        "metadata": metadata,
                    })
                })
                .collect();
            json!({
                "source": d.source,
                "mime": d.mime,
                "ingested_at_ms": d.ingested_at_ms,
                "chunks": chunks,
            })
        })
        .collect();
    let missing: Vec<Value> = export
        .not_exported
        .iter()
        .map(|(source, reason)| json!({ "source": source, "reason": reason }))
        .collect();
    json!({
        "collection": collection,
        "created_at": contextra::unix_timestamp_s(),
        "complete": false,
        "documents": documents,
        "not_exported": missing,
    })
}

fn format_export(export: &PersonExport, as_json: bool) -> Result<String, CliError> {
    if as_json {
        let missing: Vec<&str> = export
            .not_exported
            .iter()
            .map(|(s, _)| s.as_str())
            .collect();
        return to_json(&json!({
            "documents": export.documents.len(),
            "not_exported": missing,
        }));
    }
    let mut out = format!("Auskunft geschrieben: {} Dokumente", export.documents.len());
    for (source, reason) in &export.not_exported {
        out.push_str(&format!("\nNICHT ENTHALTEN: {source}: {reason}"));
    }
    Ok(printable(&out))
}
