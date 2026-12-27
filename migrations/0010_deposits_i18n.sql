-- 0010: пополнения бумажного баланса + перевод заголовков (промпт v4).
ALTER TABLE sentiment ADD COLUMN title_ru TEXT;

CREATE TABLE IF NOT EXISTS deposits (
  ts INTEGER NOT NULL,
  amount TEXT NOT NULL   -- USDC, как строка (деньги — не float)
);
