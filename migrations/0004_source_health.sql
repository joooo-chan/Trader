-- состояние опросов источников: живость ≠ «есть новые новости»
CREATE TABLE IF NOT EXISTS source_health (
  source      TEXT PRIMARY KEY,
  last_poll   INTEGER NOT NULL,
  last_ok     INTEGER,            -- последний успешный опрос
  last_added  INTEGER NOT NULL DEFAULT 0,
  fails       INTEGER NOT NULL DEFAULT 0
);
