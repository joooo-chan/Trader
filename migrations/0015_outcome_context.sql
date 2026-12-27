-- 0015: контекст индикаторов в момент сигнала. signal_outcomes — архив для
-- бэктестов фильтров; до этой миграции состояние ATR/EMA/funding/vol на
-- момент сигнала не сохранялось, и фильтры в реплее были недоступны.
ALTER TABLE signal_outcomes ADD COLUMN atr REAL;
ALTER TABLE signal_outcomes ADD COLUMN ema_fast REAL;
ALTER TABLE signal_outcomes ADD COLUMN ema_slow REAL;
ALTER TABLE signal_outcomes ADD COLUMN funding REAL;
ALTER TABLE signal_outcomes ADD COLUMN vol_spike REAL;
