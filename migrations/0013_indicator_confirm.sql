-- 0013: подтверждение сигналов техникой (SPECS §4): всплеск объёма 1ч
-- к медиане 24ч и открытый интерес (OI) из metaAndAssetCtxs.
-- Сигнал без всплеска объёма = слабее (paper понижает confidence).
ALTER TABLE indicators ADD COLUMN vol_spike REAL;
ALTER TABLE indicators ADD COLUMN oi REAL;
