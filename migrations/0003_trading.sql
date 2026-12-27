-- этап 2: бумажная торговля (SPECS §2) + версия промпта в разметке
ALTER TABLE sentiment ADD COLUMN prompt_v TEXT NOT NULL DEFAULT 'v1';

CREATE TABLE IF NOT EXISTS market_prices (
  ts     INTEGER NOT NULL,
  coin   TEXT NOT NULL,
  price  TEXT NOT NULL,          -- Decimal как строка
  PRIMARY KEY (ts, coin)
);

CREATE TABLE IF NOT EXISTS intents (
  id            INTEGER PRIMARY KEY,
  news_id       INTEGER REFERENCES news(id),
  action        TEXT NOT NULL,     -- 'open_long' | 'open_short' | 'skip'
  reason        TEXT NOT NULL,
  risk_verdict  TEXT NOT NULL,     -- 'approved' | 'vetoed: ...'
  created_at    INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS orders (
  id            INTEGER PRIMARY KEY,
  intent_id     INTEGER NOT NULL REFERENCES intents(id),
  client_oid    TEXT NOT NULL UNIQUE,
  venue         TEXT NOT NULL,     -- 'paper' | 'hl_testnet' | 'hl_mainnet'
  side          TEXT NOT NULL,     -- 'buy' | 'sell'
  size_btc      TEXT NOT NULL,
  status        TEXT NOT NULL,     -- 'filled' | 'canceled' | 'rejected'
  created_at    INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS fills (
  id         INTEGER PRIMARY KEY,
  order_id   INTEGER NOT NULL REFERENCES orders(id),
  price      TEXT NOT NULL,
  size_btc   TEXT NOT NULL,
  fee_usdc   TEXT NOT NULL,
  filled_at  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS positions (
  id          INTEGER PRIMARY KEY,
  side        TEXT NOT NULL,       -- 'long' | 'short'
  entry_price TEXT NOT NULL,
  size_btc    TEXT NOT NULL,
  stop_price  TEXT NOT NULL,
  tp_price    TEXT NOT NULL,
  status      TEXT NOT NULL,       -- 'open' | 'closed'
  close_price TEXT,
  pnl_usdc    TEXT,
  close_reason TEXT,               -- 'stop' | 'tp' | 'signal' | 'kill'
  opened_at   INTEGER NOT NULL,
  closed_at   INTEGER
);

CREATE TABLE IF NOT EXISTS equity_snapshots (
  ts            INTEGER PRIMARY KEY,
  equity_usdc   TEXT NOT NULL,
  position_btc  TEXT NOT NULL,
  mark_price    TEXT NOT NULL,
  fear_greed    INTEGER
);
