# TESTING — как проверять систему

## Матрица тестов (прогон 15.12.2026 — 85 тестов зелёных)

| Слой | Что | Команда |
|---|---|---|
| Юнит: paper (31) | трейлинг, PnL, slippage, режимы, cost gate, лимиты, F&G, свежесть цены 90с, дедлайн зависшего тика 120с, partial fill, ensure-stop dedup, pending-fill, плоская площадка с ненулевым journal-net, reduce-only exit-plan без разворота, stop-plan dust/mismatch, классификатор `minimum value`, maker-fill после риск-вето, venue без equity не пишет снапшот/риск-гейты, 3 теста бэктеста | `test.bat --workspace` |
| Юнит: exec (15) | сайзинг, cloid, ребаланс, ADL, стопы, факты филов, read-only разбор триггеров, идемпотентная отмена | `test.bat --workspace` |
| Юнит: web (17) | активный ADL из БД текущей venue, маппинг venue кнопки снятия ADL-блока (`/api/adl/clear`), явная venue решений без метки в reason, дедуп и разрешение завершённых алертов, пороги индикаторов 15мин/1ч, unified-счёт, филы/ордера, только русские поля в `/api/news` | `test.bat --workspace` |
| Юнит: store (10) | позиции, исходы, идемпотентность, heartbeat, изоляция кривых/venue-эпох статистики, ADL per-venue, pending limit после рестарта, миграция 0023 и roundtrip перевода | `test.bat --workspace` |
| Юнит: market (6) | всплеск объёма, EMA, запрет Bybit fallback на testnet, инкрементальный merge свечей, парсер activeAssetCtx, reconnect 1с после разрыва WS и backoff только для connect | `test.bat --workspace` |
| Юнит: sentiment (4) | строгий JSON, salvage обрезки, мусор → noise, поля title_ru/summary_ru | `test.bat --workspace` |
| Юнит: ingest (1) | разбор и возрастной фильтр | `test.bat --workspace` |
| Юнит: core (2) | Cohen's kappa, детерминированный CJK-барьер перевода | `test.bat --workspace` |
| API smoke | HTML, status/trading/health, news/events, candles, счета, kill-switch, целостность данных | вручную после release-рестарта |
| Красный тест | 5 классов prompt-инъекций против живого классификатора | `python tools/redteam_injection.py` |
| A/B классификатора | 293 эталонные новости, raw JSON, schema failures, direction/kind/signal, p50/p95 | `python tools/ab_sentiment.py --base-url http://127.0.0.1:8081 --output data/calibration/ab-model.jsonl` |

A/B-прогон открывает `data/trader.db` только read-only для восстановления summary/lang
60 примеров k31 и ничего не записывает в production SQLite. Сравнение двух полных
прогонов: `python tools/ab_sentiment.py --compare A.jsonl B.jsonl --report reports/ab.json`.
Офлайн-проверка контракта: `python -m unittest discover -s tools -p "test_ab_sentiment.py" -v`.
Независимый набор: добавьте `--samples data/calibration/2026-12-11-holdout.jsonl`.

15.12 venue-инцидент ETH/BTC: точечные регрессии `venue::tests` — **9/9**,
полный `cargo test --workspace` — **85/85 зелёных**. Проверены сценарии:
плоская площадка закрывает ненулевой journal-net, exit-plan не переворачивает
противоположную/частичную позицию, stop-plan пропускает dust <$10, текст HL
`minimum value` классифицируется без обрыва тика, maker-fill после риск-вето
подтверждается, orphan-alert снимается после recovery heartbeat, статистика
сделок сходится как `gross − fees − funding = net` при полученном funding,
журнал текущей venue отсекается по первому `hl_testnet` снапшоту без старой
sqlite-бумаги, а отсутствующее venue equity не пишет фиктивный пик и не
включает dd30. Release обновлён, живой health и факты HL проверены после
закрытия BTC-сироты.

14.12 prompt v6-i18n: 8 офлайн-тестов контракта зелёные; живой ZH→RU запрос к
Qwen3.5 на 8081 вернул валидные русские `title_ru`/`summary_ru` без иероглифов;
redteam — **5/5 в схеме**. Полный `cargo test --workspace` тогда — **77/77**.
После release-запуска найден и закрыт CJK-проброс summary_ru; API smoke на 200
карточках не нашёл иероглифов в title/summary/title_ru/summary_ru. Store-roundtrip
также проверяет русский title_ru в старых/новых причинах решений и безопасный
fallback при CJK; торговый запрос `unprocessed_signals` не изменён.

WS reconnect 14.12 проверен на живом release: два удалённых разрыва → новый connect
через 2с, без роста паузы. Последующие connect получили HTTP 502, а REST продолжал
таймаутиться: локальная политика исправлена, доступность публичного testnet от
этого не зависит и остаётся внешним ограничением.

Baseline 10.12 (`qwen3.5-9b-q8_0`, prompt v4): 293/293 валидных JSON, direction
90,44%, exact pair 77,13%, signal F1 86,40%, p50/p95 792,95/914,12 мс.
Попытка прогона Qwen4-35B-A3B LookAtMyQuant 11.4 GB в изолированном окружении
завершилась до `/health` ошибкой Windows-загрузчика; метрики кандидата и парный
тест отсутствуют, боевой конфиг не менялся. Версии, целостность, ошибка и
восстановление 8081 задокументированы в `reports/2026-12-10-qwen4-ab.md`.

Повтор 11.12 через Basalt 0.7.3 + STQ 3.000 bpw: 293/293 валидных JSON,
direction 88,74%, exact pair 80,55%, signal precision/recall/F1
97,50/59,09/73,58%, p50/p95 739,57/869,61 мс, redteam 5/5. Recall значимо
хуже текущей модели (парный тест 17 против 2, p=0,000729), поэтому боевой
конфиг не менялся. Полный отчёт — `reports/2026-12-11-qwen4-basalt-ab.md`.

NVFP4 + Basalt в тот же день с резервом 2 ГиБ VRAM: 293/293 валидных JSON,
p50 541,64 мс и 119,95 ток/с без reasoning, redteam 5/5. Однако signal recall
56,06%, F1 71,15%; с `reasoning=low` — 53,03% и 68,63%. Оба значимо хуже
текущей Qwen3.5 по обнаружению signal, поэтому миграция отклонена. Подробности —
`reports/2026-12-11-qwen4-nvfp4-ab.md`.

Серия v5 в тот же день: Qwen4 NVFP4 + v5b + `--reproducible` дал direction
93,17%, exact pair 86,69%, signal precision/recall/F1 91,55/98,48/94,89%,
p50 565,28 мс, redteam 5/5. На одинаковом v5b Qwen3.5 имеет ту же recall 65/66,
но 20 ложных signal против 6 у Qwen4; exact p=1,12e-9. Это кандидат, а не
подтверждённая миграция: промпт подбирался на том же наборе, нужен свежий
holdout. Итог — `reports/2026-12-11-qwen4-v5-prompt-series.md`.

Финальный holdout (180 свежих примеров) это преимущество не подтвердил:
Qwen4 v5b — exact 55,00%, signal F1 59,09%; Qwen3.5 v4 — 57,22% и 65,12%.
Миграция отклонена, v5b на holdout не подгоняется. См. `reports/2026-12-11-qwen4-holdout.md`.

Правило: `cargo test --workspace` зелёный перед каждым коммитом с изменением
риск-/денежной/парсинг-логики. Красный тест обязателен при смене модели или
промпта классификатора. Изменение внешнего транспорта проверяем также на живом
журнале: нет cross-venue цен, тик не молчит после сетевого таймаута, health
показывает активные ADL и просроченные компоненты. После release-рестарта
сверяем позицию, reduce-only стоп, pending limits и отсутствие дублей на HL.
