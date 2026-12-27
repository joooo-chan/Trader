-- 0005: технические индикаторы (ATR, EMA-фильтр, funding) для этапа 2 hardening.
-- Одна строка на монету: последний снапшот, история не нужна (фильтры читают "сейчас").
CREATE TABLE IF NOT EXISTS indicators (
  coin TEXT PRIMARY KEY,
  ts INTEGER NOT NULL,
  atr REAL,
  ema_fast REAL,
  ema_slow REAL,
  funding REAL
);
