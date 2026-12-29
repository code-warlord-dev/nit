-- Постоянная фикстура: дельта схемы nit v2 (2026-12-26) — связи заметок.
CREATE TABLE note_links (
    from_note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    to_note_id INTEGER NOT NULL,
    PRIMARY KEY (from_note_id, to_note_id)
);
CREATE INDEX idx_note_links_to ON note_links(to_note_id);
