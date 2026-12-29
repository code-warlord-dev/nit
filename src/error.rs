use std::path::PathBuf;
use thiserror::Error;

/// Ошибки «Нити».
#[derive(Debug, Error)]
pub enum NitError {
    #[error("заметка #{0} не найдена")]
    NoteNotFound(i64),

    #[error("нить «{0}» не найдена")]
    ThreadNotFound(String),

    #[error("нить «{0}» уже существует")]
    ThreadExists(String),

    #[error("пустая заметка: нечего записывать")]
    EmptyNote,

    #[error("пустое имя нити")]
    EmptyThreadName,

    #[error("пустой тег")]
    EmptyTag,

    #[error("пустой поисковый запрос")]
    EmptyQuery,

    #[error("неизвестный вид заметки: {0}")]
    InvalidKind(String),

    #[error("не удалось запустить редактор «{editor}»: {source}")]
    EditorLaunch {
        editor: String,
        #[source]
        source: std::io::Error,
    },

    #[error("редактор завершился с ошибкой (код {0})")]
    EditorFailed(i32),

    #[error("редактор завершился с ошибкой (код {0}); набранный текст сохранён в {1}")]
    EditorFailedWithDraft(i32, PathBuf),

    #[error("ошибка базы данных: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("ошибка ввода-вывода: {0}")]
    Io(#[from] std::io::Error),

    #[error("ошибка JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, NitError>;
