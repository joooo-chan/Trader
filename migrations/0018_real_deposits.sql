-- Депозиты реальных аккаунтов HL (для честной базы PnL: прирост эквити от
-- пополнений — не доходность). Записи вносит оператор по факту переводов.
CREATE TABLE real_deposits(
  ts INTEGER NOT NULL,
  venue TEXT NOT NULL,
  amount_usdc TEXT NOT NULL
);
CREATE INDEX idx_real_deposits_venue ON real_deposits(venue, ts);
