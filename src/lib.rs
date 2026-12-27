//! Нить — личная память, которая переживает сессию.

pub mod backup;
pub mod editor;
pub mod error;
pub mod export;
pub mod format;
pub mod insights;
pub mod model;
pub mod store;
pub mod tui;

pub use error::{NitError, Result};
pub use model::*;
pub use store::Store;

use std::path::PathBuf;

/// Путь к базе по умолчанию:
/// `$NIT_DB` → `$XDG_DATA_HOME/nit/nit.db` → `~/.local/share/nit/nit.db`.
pub fn default_db_path() -> PathBuf {
    if let Some(db) = std::env::var_os("NIT_DB")
        && !db.is_empty()
    {
        return PathBuf::from(db);
    }
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".local").join("share"))
        })
        .unwrap_or_else(|| PathBuf::from("."));
    data_home.join("nit").join("nit.db")
}
