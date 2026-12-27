-- ADL/ликвидация: подавленные монеты персистентны по venue. Раньше блок
-- «переоткрытие запрещено до ручного разбора» жил в HashSet в памяти:
-- каждый рестарт traderd молча снимал его, детектор спамил тем же critical
-- (инцидент 07.12: 8 повторов за час на 26 dev-рестартах), а зеркало после
-- рестарта заново открывало подавленную монету. venue — изоляция сред
-- (testnet/mainnet не делят блоки друг друга).
CREATE TABLE IF NOT EXISTS adl_suppressed(
  venue TEXT NOT NULL,
  coin  TEXT NOT NULL,
  ts    INTEGER NOT NULL,
  PRIMARY KEY (venue, coin)
);
