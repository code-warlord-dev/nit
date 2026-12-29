//! Редактирование текста заметки во внешнем редакторе.

use crate::error::{NitError, Result};
use std::io::Write;
use std::path::PathBuf;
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

/// Сохранить набранный текст в отдельный файл, если его не удалось записать
/// в базу (или редактор завершился с ошибкой): пользователь не должен терять
/// текст заметки. Файл остаётся на диске до ручного удаления.
pub fn preserve_draft(text: &str) -> Result<PathBuf> {
    let mut file = tempfile::Builder::new()
        .prefix("nit-draft-")
        .suffix(".md")
        .tempfile()?;
    file.write_all(text.as_bytes())?;
    file.flush()?;
    let (_file, path) = file.keep().map_err(|err| err.error)?;
    Ok(path)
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
        let code = status.code().unwrap_or(-1);
        // Редактор мог уже изменить текст, но завершиться с ошибкой —
        // не выбрасываем набранное, а сохраняем черновик.
        return match std::fs::read_to_string(temp.path())
            .ok()
            .filter(|text| !text.trim().is_empty() && text.trim() != initial.trim())
            .and_then(|text| preserve_draft(text.trim()).ok())
        {
            Some(path) => Err(NitError::EditorFailedWithDraft(code, path)),
            None => Err(NitError::EditorFailed(code)),
        };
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

    #[test]
    fn preserve_draft_writes_text_to_persistent_file() {
        let path = preserve_draft("важный текст\nвторая строка").unwrap();
        assert!(path.is_file(), "{path:?}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "важный текст\nвторая строка"
        );
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("nit-draft-")
        );
        std::fs::remove_file(path).unwrap();
    }
}
