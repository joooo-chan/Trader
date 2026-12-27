-- 0016: персистентные лимитные входы. Очередь pending-лимитов жила в памяти
-- движка и терялась при рестарте (инцидент 06.12 19:21: ETH-лимит исчез без
-- fill/expiry при деплое). Теперь движок восстанавливает её из БД.
CREATE TABLE IF NOT EXISTS pending_limits (
  news_id   INTEGER PRIMARY KEY,
  coin      TEXT NOT NULL,
  side      TEXT NOT NULL,
  limit_px  TEXT NOT NULL,
  size      TEXT NOT NULL,
  stop_px   TEXT NOT NULL,
  tp_px     TEXT NOT NULL,
  expires   INTEGER NOT NULL
);
