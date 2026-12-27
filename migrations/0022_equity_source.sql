-- Разметка источника кривой эквити: paper-эпоха (виртуальные $11k) и
-- venue-эпоха (реальные $1194) — разные деньги. Риск-гейты (стоп просадки
-- 30%, дневной стоп-предел, адаптивный режим) обязаны считаться только
-- по своей кривой: иначе пик бумажной эпохи ($11 397) вечно держит
-- venue-эпоху в «просадке −89%» и блокирует входы (инцидент миграции 07.12).
ALTER TABLE equity_snapshots ADD COLUMN source TEXT NOT NULL DEFAULT 'paper';
CREATE INDEX IF NOT EXISTS idx_equity_src ON equity_snapshots(source, ts);
