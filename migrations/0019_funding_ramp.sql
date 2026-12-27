-- Честная экономика позиций (07.12): funding начисляется и копится на
-- открытой позиции (раньше не учитывался в PnL вообще); у fiat-депозитов
-- записываем рублёвую сторону (издержки рампа для окупаемости).
ALTER TABLE positions ADD COLUMN funding_accrued TEXT NOT NULL DEFAULT '0';
ALTER TABLE real_deposits ADD COLUMN fiat_rub TEXT;
