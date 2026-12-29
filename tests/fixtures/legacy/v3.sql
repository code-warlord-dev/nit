-- Постоянная фикстура: дельта схемы nit v3 (2026-12-27) — уверенность.
ALTER TABLE notes ADD COLUMN confidence TEXT NOT NULL DEFAULT 'fact';
