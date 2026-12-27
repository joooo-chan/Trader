-- 0006: мультипозиции. Монета на позиции; до этого была неявно одна позиция BTC.
ALTER TABLE positions ADD COLUMN coin TEXT NOT NULL DEFAULT 'BTC';
