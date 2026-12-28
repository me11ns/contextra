//! Rangbasierte Sperren (`lock_order` Laufzeitprüfung und `ranked_mutex` Compile-Time-Prüfung).

pub(crate) mod lock_order;
pub(crate) mod ranked_mutex;
