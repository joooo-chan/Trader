-- 0023: русский перевод описания новости; оригинал остаётся в news.summary.
ALTER TABLE sentiment ADD COLUMN summary_ru TEXT;
