CREATE TABLE IF NOT EXISTS news (
  id            INTEGER PRIMARY KEY,
  source        TEXT NOT NULL,
  external_id   TEXT,
  url           TEXT NOT NULL,
  title         TEXT NOT NULL,
  summary       TEXT,
  lang          TEXT NOT NULL,
  published_at  INTEGER NOT NULL,
  fetched_at    INTEGER NOT NULL,
  title_hash    TEXT NOT NULL,
  UNIQUE(source, url)
);
CREATE INDEX IF NOT EXISTS idx_news_published ON news(published_at);
CREATE INDEX IF NOT EXISTS idx_news_title_hash ON news(title_hash);

CREATE TABLE IF NOT EXISTS fng (
  ts              INTEGER PRIMARY KEY,
  value           INTEGER NOT NULL,
  classification  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS events (
  id         INTEGER PRIMARY KEY,
  ts         INTEGER NOT NULL,
  level      TEXT NOT NULL,   -- 'info' | 'warn' | 'critical'
  component  TEXT NOT NULL,
  message    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_ts ON events(ts);
