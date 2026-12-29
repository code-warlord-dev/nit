-- Постоянная фикстура: дельта схемы nit v4 (2026-12-27) — контекст/зачем/о чём.
ALTER TABLE notes ADD COLUMN context TEXT;
ALTER TABLE notes ADD COLUMN why TEXT;
ALTER TABLE notes ADD COLUMN about TEXT;
