-- 0012: индекс выборок цен по монете. PK (ts, coin) не покрывает
-- WHERE coin=? ORDER BY ts DESC (latest_price_ts, price_near) — с ростом
-- таблицы (~250k тиков/сутки) каждый запрос цены был full scan.
-- Retention (DELETE старых тиков) выполняет trader-market.
CREATE INDEX IF NOT EXISTS idx_prices_coin_ts ON market_prices(coin, ts);
