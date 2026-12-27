-- 0009: OHLC-свечи 1h для графика цены (Lightweight Charts).
-- Пишет индикаторный цикл trader-market (candleSnapshot каждые 5 мин).
CREATE TABLE IF NOT EXISTS candles (
  coin TEXT NOT NULL,
  ts INTEGER NOT NULL,   -- open time свечи, секунды
  o REAL NOT NULL,
  h REAL NOT NULL,
  l REAL NOT NULL,
  c REAL NOT NULL,
  PRIMARY KEY (coin, ts)
);
