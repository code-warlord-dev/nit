-- Постоянная фикстура: дельта схемы nit v6 (2026-12-29) — uid заметок.
ALTER TABLE notes ADD COLUMN uid TEXT;
UPDATE notes SET uid = lower(hex(randomblob(16))) WHERE uid IS NULL OR uid = '';
CREATE UNIQUE INDEX idx_notes_uid ON notes(uid);
