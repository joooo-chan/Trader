-- этап 1: сентимент-разметка новостей (SPECS §2)
CREATE TABLE IF NOT EXISTS sentiment (
  news_id       INTEGER PRIMARY KEY REFERENCES news(id),
  model         TEXT NOT NULL,
  tier          TEXT NOT NULL,          -- 'tier_s' | 'tier_m' | 'reference'
  escalated     INTEGER NOT NULL DEFAULT 0,
  direction     TEXT NOT NULL,          -- 'long' | 'short' | 'neutral'
  confidence    REAL NOT NULL,
  kind          TEXT NOT NULL,          -- 'signal' | 'macro' | 'press_release' | 'noise'
  assets        TEXT NOT NULL,          -- JSON-массив
  rationale     TEXT NOT NULL,
  parse_failure INTEGER NOT NULL DEFAULT 0,  -- 1 = невалидный JSON от модели
  latency_ms    INTEGER NOT NULL,
  created_at    INTEGER NOT NULL
);
