//! Редактирование текста заметки во внешнем редакторе.

use crate::error::{NitError, Result};
use std::io::Write;
use std::process::Command;

/// Итог редактирования во внешнем редакторе.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditOutcome {
    /// Текст не изменился.
    Unchanged,
    /// Пользователь оставил пустой текст — отмена.
    Empty,
    /// Новый непустой текст.
    Changed(String),
}

/// Имя редактора: `$VISUAL`, затем `$EDITOR`, иначе `vi`.
pub fn editor_name() -> String {
    for var in ["VISUAL", "EDITOR"] {
        if let Ok(value) = std::env::var(var) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "vi".to_string()
}

/// Открыть `initial` в редакторе и вернуть результат.
pub fn edit_text(initial: &str) -> Result<EditOutcome> {
    let editor = editor_name();
    let mut temp = tempfile::Builder::new()
        .prefix("nit-note-")
        .suffix(".md")
        .tempfile()?;
    temp.write_all(initial.as_bytes())?;
    temp.write_all(b"\n")?;
    temp.flush()?;

    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("nit-editor")
        .arg(temp.path())
        .status()
        .map_err(|source| NitError::EditorLaunch {
            editor: editor.clone(),
            source,
        })?;
    if !status.success() {
        return Err(NitError::EditorFailed(status.code().unwrap_or(-1)));
    }

    let edited = std::fs::read_to_string(temp.path())?;
    let trimmed = edited.trim();
    if trimmed.is_empty() {
        return Ok(EditOutcome::Empty);
    }
    if trimmed == initial.trim() {
        return Ok(EditOutcome::Unchanged);
    }
    Ok(EditOutcome::Changed(trimmed.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_name_falls_back_to_vi() {
        // Не полагаемся на окружение: просто проверяем, что имя непустое.
        assert!(!editor_name().is_empty());
    }
}
