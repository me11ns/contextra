//! Grenzen der Sandbox. Unzulässige Werte werden abgelehnt, nie zurechtgestutzt.

use std::time::Duration;

use crate::SandboxError;

/// Elemente je Funktionstabelle; höchstens eine Tabelle je Modul.
pub const MAX_TABLE_ELEMENTS: usize = 10_000;

const PAGE: usize = 64 * 1024;
const MIB: usize = 1024 * 1024;

const MAX_FUEL: u64 = 1_000_000_000_000;
const MAX_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_MEMORY: usize = 1024 * MIB;
const MAX_DATA: usize = 64 * MIB;
const MAX_CONCURRENT: usize = 256;

/// Grenzen je Ausführung (außer [`Self::max_concurrent`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxConfig {
    /// Rechenbudget in wasmtime-Fuel (etwa eine Einheit je Instruktion und je kopiertem Byte).
    pub fuel: u64,
    /// Wanduhr je Aufruf, einschließlich Kompilieren.
    pub timeout: Duration,
    /// Linearer Speicher des Gasts, Vielfaches von 64 KiB.
    pub max_memory_bytes: usize,
    /// Länge der Eingabe; 0 erlaubt nur leere Eingaben.
    pub max_input_bytes: usize,
    /// Länge der gesamten Ausgabe; 0 verbietet Ausgabe.
    pub max_output_bytes: usize,
    /// Länge des WASM-Binärmoduls.
    pub max_module_bytes: usize,
    /// Gleichzeitige Ausführungen; weitere Aufrufe werden abgelehnt, nicht eingereiht.
    pub max_concurrent: usize,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            fuel: 10_000_000,
            timeout: Duration::from_secs(5),
            // Ein Rust-Gast startet schon mit gut 1 MiB Stack.
            max_memory_bytes: 16 * MIB,
            max_input_bytes: MIB,
            max_output_bytes: MIB,
            max_module_bytes: 2 * MIB,
            max_concurrent: 4,
        }
    }
}

impl SandboxConfig {
    pub(crate) fn validate(&self) -> Result<(), SandboxError> {
        let reject = |field, reason| Err(SandboxError::InvalidConfig { field, reason });
        if self.fuel == 0 || self.fuel > MAX_FUEL {
            return reject("fuel", "erlaubt sind 1 bis 10^12");
        }
        if self.timeout.is_zero() || self.timeout > MAX_TIMEOUT {
            return reject("timeout", "erlaubt ist mehr als 0 bis 600 s");
        }
        let memory = self.max_memory_bytes;
        if memory == 0 || memory > MAX_MEMORY || !memory.is_multiple_of(PAGE) {
            return reject(
                "max_memory_bytes",
                "erlaubt sind Vielfache von 64 KiB bis 1 GiB",
            );
        }
        if self.max_input_bytes > MAX_DATA {
            return reject("max_input_bytes", "höchstens 64 MiB");
        }
        if self.max_output_bytes > MAX_DATA {
            return reject("max_output_bytes", "höchstens 64 MiB");
        }
        if self.max_module_bytes == 0 || self.max_module_bytes > MAX_DATA {
            return reject("max_module_bytes", "erlaubt sind 1 Byte bis 64 MiB");
        }
        if self.max_concurrent == 0 || self.max_concurrent > MAX_CONCURRENT {
            return reject("max_concurrent", "erlaubt sind 1 bis 256");
        }
        Ok(())
    }
}
