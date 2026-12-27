-- 0011: отдельный учёт издержек (SPECS §5): комиссии накапливаются,
-- отчётность показывает gross (до комиссий), net и сумму комиссий.
ALTER TABLE positions ADD COLUMN fees_usdc TEXT;

-- Бэкфилл: формула комиссий детерминирована (0.045%/сторона, тейкер HL):
-- fees = (entry + exit) × size × 0.00045. Для сделок, закрытых до миграции.
UPDATE positions SET fees_usdc = printf('%.8f',
  (CAST(entry_price AS REAL) + CAST(close_price AS REAL))
  * CAST(size_btc AS REAL) * 0.00045)
WHERE status = 'closed' AND fees_usdc IS NULL;
