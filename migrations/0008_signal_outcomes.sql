-- 0008: журнал исходов сигналов (наработки/05 §2).
-- Для КАЖДОГО направленного сигнала фиксируем цену t0 и потом до заполняем
-- доходность через 1ч/4ч/24ч (в сторону сигнала, %). Отвечает на вопрос
-- «есть ли в потоке новостей эксплуатируемый дрейф» независимо от сделок.
CREATE TABLE IF NOT EXISTS signal_outcomes (
  news_id INTEGER PRIMARY KEY,
  coin TEXT NOT NULL,
  direction TEXT NOT NULL,
  confidence REAL NOT NULL,
  t0 INTEGER NOT NULL,
  price0 REAL NOT NULL,
  r1h REAL,
  r4h REAL,
  r24h REAL
);
CREATE INDEX IF NOT EXISTS idx_outcomes_t0 ON signal_outcomes(t0);
