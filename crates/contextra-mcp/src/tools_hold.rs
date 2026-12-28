//! MCP-Handler für Legal-Hold-Operationen über `contextra::compliance(&db)` (`D-231`, `L-8`).
//!
//! `contextra_hold_set` sperrt eine Quelle gegen Änderungen und physisches Löschen,
//! `contextra_hold_release` hebt einen Hold auf (und holt eine ausstehende physische Löschung
//! nach, sobald der letzte Hold fällt) und `contextra_hold_state` liest den aktuellen Zustand.

use crate::protocol::McpError;
use crate::server::McpServer;
use crate::validation::{optional_str, validate_collection_name};
use serde_json::{json, Value};

/// Höchstlänge für `source`, `hold_id` und `reason` in Bytes.
const MAX_HOLD_FIELD_BYTES: usize = 4096;

fn required_field<'a>(args: &'a Value, key: &str) -> Result<&'a str, McpError> {
    let value = args
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| McpError::invalid_params(format!("missing or invalid {key}")))?;
    if value.is_empty() || value.len() > MAX_HOLD_FIELD_BYTES || value.as_bytes().contains(&0) {
        return Err(McpError::invalid_params(format!(
            "{key} must be 1..{MAX_HOLD_FIELD_BYTES} bytes without NUL"
        )));
    }
    Ok(value)
}

fn collection_arg_checked(args: &Value) -> Result<&str, McpError> {
    let collection = optional_str(args, "collection")?.unwrap_or("default");
    validate_collection_name(collection)?;
    Ok(collection)
}

impl McpServer {
    fn require_hold_write_permission(&self, args: &Value) -> Result<(), McpError> {
        if !self.sandbox.policy().allow_db_writes || !self.allow_erase {
            return Err(McpError::invalid_params("erase disabled"));
        }
        if args.get("confirm").and_then(Value::as_bool) != Some(true) {
            return Err(McpError::invalid_params("confirm must be explicitly true"));
        }
        Ok(())
    }

    /// Setzt einen Legal Hold auf alle Dokumente der Quelle `source`.
    pub(crate) async fn handle_hold_set(&self, args: &Value) -> Result<Value, McpError> {
        self.require_hold_write_permission(args)?;
        let collection = collection_arg_checked(args)?;
        let source = required_field(args, "source")?;
        let hold_id = required_field(args, "hold_id")?;
        let reason = required_field(args, "reason")?;

        contextra::compliance(&self.db)
            .set_hold(collection, source, hold_id, reason)
            .await
            .map_err(McpError::from)?;

        Ok(json!({
            "ok": true,
            "collection": collection,
            "source": source,
            "hold_id": hold_id,
            "restricted": true,
        }))
    }

    /// Hebt den Legal Hold `hold_id` auf der Quelle `source` auf.
    pub(crate) async fn handle_hold_release(&self, args: &Value) -> Result<Value, McpError> {
        self.require_hold_write_permission(args)?;
        let collection = collection_arg_checked(args)?;
        let source = required_field(args, "source")?;
        let hold_id = required_field(args, "hold_id")?;

        let state = contextra::compliance(&self.db)
            .release_hold(collection, source, hold_id)
            .await
            .map_err(McpError::from)?;

        Ok(json!({
            "ok": true,
            "collection": collection,
            "source": source,
            "hold_id": hold_id,
            "holds": state.holds,
            "restricted": state.restricted,
        }))
    }

    /// Liest den aktuellen Legal-Hold-Zustand der Quelle `source`.
    pub(crate) async fn handle_hold_state(&self, args: &Value) -> Result<Value, McpError> {
        let collection = collection_arg_checked(args)?;
        let source = required_field(args, "source")?;

        let state = contextra::compliance(&self.db)
            .hold_state(collection, source)
            .await
            .map_err(McpError::from)?;

        Ok(json!({
            "collection": collection,
            "source": source,
            "holds": state.holds,
            "restricted": state.restricted,
        }))
    }
}
