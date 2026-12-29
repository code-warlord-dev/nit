-- Постоянная фикстура: дельта схемы nit v5 (2026-12-28) — журнал уверенности.
CREATE TABLE confidence_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    old_confidence TEXT,
    new_confidence TEXT NOT NULL,
    changed_at TEXT NOT NULL
);
CREATE INDEX idx_confidence_history_note ON confidence_history(note_id);
