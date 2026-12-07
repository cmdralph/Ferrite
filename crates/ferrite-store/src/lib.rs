//! Persistent and per-tab storage for the engine.
//!
//! Web Storage (HTML §12.2): [`StorageArea`] is one origin's key/value map
//! with its quota, [`LocalStorage`] is the process-wide `localStorage`
//! service backed by SQLite, and [`SessionStorage`] holds a tab's
//! `sessionStorage` areas in memory.
//!
//! Origins are passed as serialized origins (HTML §7.1.1 "serialization of
//! an origin"); the bindings never call in with an opaque origin (those get
//! a SecurityError instead, HTML §12.2.2 / §12.2.3).

pub mod area;
pub mod local;
pub mod session;

pub use area::{QUOTA_CODE_UNITS, StorageArea, StorageChange, StorageError, utf16_len};
pub use local::LocalStorage;
pub use session::SessionStorage;
