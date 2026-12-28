//! # Lebensdauer eines `LsmStorage` (WP-L1, `R-4`, `D-27`, `DEC-25`, `DEC-43`)
//!
//! Die Implementierung liegt auf Crate-Wurzelebene in [`crate::lifetime`]; dieses
//! Modul hält die Re-Exports für bestehende Aufrufer in `lsm`.

pub(crate) use crate::lifetime::{acquire_dir_lock, StoreLifetime, StoreSpawner};
