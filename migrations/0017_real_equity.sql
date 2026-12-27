-- История эквити реальных аккаунтов HL (mainnet/testnet), отдельно от paper.
-- Пишется read-only поллингом /api/real (не чаще раза в 15с на аккаунт).
CREATE TABLE real_equity(
  ts INTEGER NOT NULL,
  venue TEXT NOT NULL,
  equity_usdc TEXT NOT NULL,
  PRIMARY KEY (ts, venue)
);
CREATE INDEX idx_real_equity_venue ON real_equity(venue, ts);
