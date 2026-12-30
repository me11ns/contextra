//! Fehler der Sandbox. Jede Grenze hat ihre eigene Variante.

/// Warum eine Ausführung abgelehnt oder abgebrochen wurde.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SandboxError {
    #[error("unzulässige Konfiguration {field}: {reason}")]
    InvalidConfig {
        field: &'static str,
        reason: &'static str,
    },
    #[error("Modul hat {len} Byte, erlaubt sind {limit}")]
    ModuleTooLarge { len: usize, limit: usize },
    #[error("Eingabe hat {len} Byte, erlaubt sind {limit}")]
    InputTooLarge { len: usize, limit: usize },
    #[error("bereits {limit} Ausführungen aktiv")]
    Busy { limit: usize },
    #[error("ungültiges Modul: {0}")]
    InvalidModule(String),
    #[error("Import {module}.{name} ist nicht erlaubt")]
    ForbiddenImport { module: String, name: String },
    #[error("Fuel-Budget von {limit} verbraucht")]
    FuelExhausted { limit: u64 },
    #[error("Zeitgrenze von {limit_ms} ms überschritten")]
    Timeout { limit_ms: u128 },
    #[error("Speicher von {requested} Byte verlangt, erlaubt sind {limit}")]
    MemoryLimit { requested: usize, limit: usize },
    #[error("Tabelle mit {requested} Elementen verlangt, erlaubt sind {limit}")]
    TableLimit { requested: usize, limit: usize },
    #[error("Ausgabe überschreitet {limit} Byte")]
    OutputLimit { limit: usize },
    #[error("Gast abgebrochen: {0}")]
    Trap(String),
    #[error("Laufzeitfehler der Sandbox: {0}")]
    Internal(String),
}
