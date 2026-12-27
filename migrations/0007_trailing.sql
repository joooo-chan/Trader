-- 0007: трейлинг-стоп. peak_price = лучшая цена с момента входа
-- (минимум для шорта, максимум для лонга). NULL = ещё не обновлялся.
ALTER TABLE positions ADD COLUMN peak_price TEXT;
