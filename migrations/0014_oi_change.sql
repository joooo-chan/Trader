-- 0014: OI-подтверждение сигналов (SPECS §4, дополнение к 0013).
-- oi_ref/oi_ref_ts — референс открытого интереса ~часовой давности;
-- oi_chg — изменение OI к референсу (доля, 0.02 = +2%). Считает trader-market.
ALTER TABLE indicators ADD COLUMN oi_ref REAL;
ALTER TABLE indicators ADD COLUMN oi_ref_ts INTEGER;
ALTER TABLE indicators ADD COLUMN oi_chg REAL;
