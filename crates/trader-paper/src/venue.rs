//! Исполнение решений движка на площадке (ADR-0008, этап 4).
//! Движок решений ОДИН (те же чистые функции, что в бэктесте — AGENTS
//! запрещает раздвоение логики боя и бэктеста); меняется только брокер:
//! Local = бумажные филы в SQLite, Venue = ордера на HL + факты с биржи.
//! SQLite-журнал остаётся: positions/equity_snapshots — для статистики,
//! бэктест-ленты и дашборда; записи в него идут ФАКТАМИ с площадки.

use anyhow::{Context, Result};
use std::sync::Arc;
use trader_core::{Decimal, dec};
use trader_exec::HlVenue;
use trader_store::{PositionRow, Store};

/// Знаковый размер позиции: лонг +, шорт −.
fn signed(side: &str, size: Decimal) -> Decimal {
    if side == "long" { size } else { -size }
}

pub enum Broker {
    /// Бумажный портфель (песочница, этап 2): филы по оценке mark±slippage.
    Local,
    /// Прямая торговля на HL (этап 4): входы/выходы ордерами, факты с биржи.
    Venue { v: Arc<HlVenue>, name: &'static str },
}

impl Broker {
    /// true, если решения исполняются на площадке (нужны стопы-триггеры,
    /// reconcile по факту позиций, ADL-детектор).
    pub fn is_venue(&self) -> bool { matches!(self, Broker::Venue { .. }) }

    /// Тег кривой эквити для риск-гейтов: 'paper' у песочницы, имя площадки
    /// (hl_testnet/hl_mainnet) у venue. Общий 'venue' нельзя — тестнет и
    //  мейннет это разные деньги, пик чужой эпохи отравил бы dd30 (0022).
    pub fn tag(&self) -> &'static str {
        match self {
            Broker::Local => "paper",
            Broker::Venue { name, .. } => name,
        }
    }

    /// Подключение venue-брокера. `testnet` — площадка; `secrets_path` —
    /// тот же ключ, что у exec (агентский кошелёк).
    pub async fn venue(secrets_path: &str, testnet: bool) -> Result<Self> {
        let raw = std::fs::read_to_string(secrets_path)
            .with_context(|| format!("нет {secrets_path}: venue-брокеру нужен ключ"))?;
        #[derive(serde::Deserialize)]
        struct Secrets { hl_private_key: String }
        let secrets: Secrets = toml::from_str(&raw).context("битый secrets.toml")?;
        let v = HlVenue::connect(&secrets.hl_private_key, testnet).await
            .context("venue connect")?;
        Ok(Broker::Venue { v: Arc::new(v),
                           name: if testnet { "hl_testnet" } else { "hl_mainnet" } })
    }

    /// Эквити для сайзинга/риск-гейтов. Local → None (движок считает сам
    /// из журнала); Venue → факт account_value с площадки.
    pub async fn equity(&self) -> Result<Option<Decimal>> {
        match self {
            Broker::Local => Ok(None),
            Broker::Venue { v, .. } => Ok(Some(v.account_equity().await?)),
        }
    }

    /// ADL-блок монеты: позиция раньше исчезла с площадки мимо уровней —
    /// переоткрытие запрещено до ручного разбора (снятие блока — кнопкой
    /// в мониторинге, POST /api/adl/clear). Local-режим блоков не имеет.
    pub fn adl_blocked(&self, store: &Store, coin: &str) -> Result<bool> {
        match self {
            Broker::Local => Ok(false),
            Broker::Venue { name, .. } =>
                Ok(store.adl_suppressed(name)?.contains(coin)),
        }
    }

    /// Вход по решению движка. `est_entry` — оценка (limit-цена касания или
    /// mark±slippage); Local филит по ней, Venue ставит рыночный ордер и
    /// возвращает ФАКТ (px, size). `key` — id решения (news_id/позиции):
    /// детерминированный cloid, повтор после таймаута не создаёт дубль
    /// (AGENTS: идемпотентность). Duplicate-ошибка = ордер уже исполнен
    /// при прошлой попытке → проверяем позицию на площадке и пишем журнал.
    /// После входа — стоп-триггер на бирже (страховка при падении процесса:
    /// dead man's switch до $1M оборота недоступен, висящий триггер —
    /// единственная защита). Ошибка ордера = вход не состоялся.
    pub async fn enter(&self, store: &Store, coin: &str, side: &str,
                       est_entry: Decimal, size: Decimal,
                       stop: Decimal, tp: Decimal, key: i64) -> Result<()> {
        match self {
            Broker::Local => { store.open_position(coin, side, est_entry, size, stop, tp)?; Ok(()) }
            Broker::Venue { v, name } => {
                let cl = trader_exec::det_cloid("paper-entry", coin, key);
                let res = v.market_delta(coin, signed(side, size), cl).await;
                // check_statuses отдаёт факт как (total_sz, avg_px) —
                // РАЗМЕР ПЕРВЫМ (инцидент 07.12: перепутанный порядок
                // писал в журнал size=48000 BTC → стоп на $2.3 млрд).
                let (sz, px) = match res {
                    Ok(fact) => fact.unwrap_or((size, est_entry)),
                    Err(e) if is_duplicate(&e) => {
                        // прошлая попытка дошла до биржи: позиция должна быть
                        let open = v.exchange_positions().await?
                            .into_iter().find(|(c, _)| c == coin)
                            .map(|(_, s)| s).unwrap_or(Decimal::ZERO);
                        if open.abs() < Decimal::new(1, 10) {
                            anyhow::bail!("дубль cloid, но позиции нет — {e:#}");
                        }
                        (size, store.latest_price(coin)?.unwrap_or(est_entry))
                    }
                    Err(e) => return Err(e),
                };
                store.open_position(coin, side, px, sz, stop, tp)?;
                // стоп-триггер: размер = факт, цена = стоп решения.
                // Отказ не отменяет вход: предупреждение, идемпотентный
                // повтор через ensure_stop на следующем тике.
                if let Err(e) = v.place_stop(coin, side == "long", sz, stop,
                                             trader_exec::gen_cloid()).await {
                    let _ = store.log_event("warn", "paper",
                        &format!("{coin}: стоп-триггер не встал при входе — {e:#}"));
                }
                let _ = name;
                Ok(())
            }
        }
    }

    /// Выход по стопу/трейку/тейку. Возвращает Some(фактическая/оценочная
    /// цена), если журнальную позицию можно закрыть. None = ордер не
    /// отправлялся из-за рассинхрона или пыли: вызывающий продолжает тик,
    /// журнал не трогает, новые входы блокируются флагом venue_degraded.
    pub async fn exit(&self, store: &Store, pos: &PositionRow, est_exit: Decimal,
                      reason: &str) -> Result<Option<Decimal>> {
        match self {
            Broker::Local => { let _ = (store, reason); Ok(Some(est_exit)) }
            Broker::Venue { v, .. } => {
                // Решение принимаем по ФАКТУ площадки, а не по ожиданию журнала.
                // Инцидент 15.12: journal short 0.2174 при venue short 0.0022;
                // обычный market_open без reduce-only купил 0.2174 и перевернул
                // остаток в long 0.2152. Здесь такой разворот невозможен.
                let venue_sz = v.exchange_positions().await?
                    .into_iter().find(|(c, _)| c == &pos.coin)
                    .map(|(_, s)| s).unwrap_or(Decimal::ZERO);
                let size = match exit_plan(pos, venue_sz, est_exit) {
                    ExitPlan::Flat => return Ok(Some(est_exit)), // reconcile разберётся
                    ExitPlan::Mismatch => {
                        log_position_once(store, pos.id, "exit-mismatch", "critical",
                            &format!("{}: выход {} {} пропущен — фактическая позиция площадки {} не совпадает с журналом",
                                     pos.coin, pos.side, pos.size_btc, venue_sz));
                        return Ok(None);
                    }
                    ExitPlan::Dust => {
                        log_position_once(store, pos.id, "exit-dust", "warn",
                            &format!("{}: выход {} {} ≈ < $10 пропущен — HL отклонит минимальный ордер",
                                     pos.coin, pos.side, pos.size_btc));
                        return Ok(None);
                    }
                    ExitPlan::Close(size) => size,
                };
                let cl = trader_exec::det_cloid("paper-exit", &pos.coin, pos.id);
                let fact = match v.market_close_size(&pos.coin, size, cl).await {
                    Ok(f) => f,
                    Err(e) if is_duplicate(&e) => {
                        let _ = store.log_event("warn", "paper",
                            &format!("{}: повтор paper-exit id={} — ждём reconcile по факту площадки", pos.coin, pos.id));
                        return Ok(None);
                    }
                    Err(e) if is_min_order_value(&e) => {
                        log_position_once(store, pos.id, "exit-dust", "warn",
                            &format!("{}: выход {} {} отклонён минимальным нотионалом HL — {e:#}",
                                     pos.coin, pos.side, pos.size_btc));
                        return Ok(None);
                    }
                    Err(e) => return Err(e),
                };
                // Отказ отмены не прячем: reconcile закроет журнал по факту,
                // а orphan-стоп не останется молча на площадке.
                v.cancel_coin_orders(&pos.coin).await?;
                // факт с биржи: (total_sz, avg_px) — цена вторым элементом
                Ok(Some(fact.map(|(_, px)| px).unwrap_or(est_exit)))
            }
        }
    }

    /// Подвинуть трейлинг-стоп на бирже (перевыставление триггера).
    pub async fn amend_stop(&self, _store: &Store, coin: &str, is_long: bool,
                            size: Decimal, new_stop: Decimal) -> Result<()> {
        if let Broker::Venue { v, .. } = self {
            // Отмена подтверждается: иначе старый и новый триггеры могли
            // остаться одновременно и закрыть позицию дважды.
            v.cancel_coin_orders(coin).await?;
            v.place_stop(coin, is_long, size, new_stop, trader_exec::gen_cloid()).await?;
        }
        Ok(())
    }

    /// Идемпотентная страховка каждого тика: если нужного reduce-only стопа
    /// нет — ставим снова. Совпадающий стоп не дублируем. Стоп ставится только
    /// под фактическую позицию того же направления; пыль <$10 и рассинхрон
    /// журнала не обрывают весь тик (инцидент 15.12).
    pub async fn ensure_stop(&self, store: &Store, pos: &PositionRow,
                             venue_positions: &[(String, Decimal)]) -> Result<()> {
        let Broker::Venue { v, .. } = self else { return Ok(()) };
        let venue_sz = venue_positions.iter().find(|(c, _)| c == &pos.coin)
            .map(|(_, s)| *s).unwrap_or(Decimal::ZERO);
        let mark = store.latest_price(&pos.coin)?.unwrap_or(pos.entry_price);
        match stop_plan(pos, venue_sz, mark) {
            // Плоская площадка закрывается reconcile; противоположная/частичная
            // позиция — ручной разбор, автоматически её не трогаем.
            StopPlan::Flat | StopPlan::Mismatch => return Ok(()),
            StopPlan::Dust => {
                log_position_once(store, pos.id, "stop-dust", "warn",
                    &format!("{}: стоп {} {} ≈ < $10 не ставится — HL отклонит минимальный ордер",
                             pos.coin, pos.side, pos.size_btc));
                return Ok(());
            }
            StopPlan::Place => {}
        }
        let existing = v.stop_orders(&pos.coin).await?;
        let (stop, size) = v.normalize_stop(&pos.coin, pos.stop_price, pos.size_btc);
        let matches = matching_stop_oids(&existing, stop, size);
        if let Some((_keep, duplicates)) = matches.split_first() {
            // Старые дубли (включая созданные до нормализации) снимаем точечно,
            // один рабочий триггер остаётся на месте.
            for oid in duplicates { v.cancel_order_id(&pos.coin, *oid).await?; }
            return Ok(());
        }
        v.place_stop(&pos.coin, pos.side == "long", pos.size_btc,
                     pos.stop_price, trader_exec::gen_cloid()).await
    }

    /// Реальная пост-онли заявка лимитного входа на бирже. Cloid
    /// детерминирован по (coin, news_id) — повтор после таймаута/рестарта
    /// не плодит дубли (биржа отшьёт duplicate, см. is_duplicate). Local —
    /// no-op: там лимит симулируется касанием цены по фиду.
    pub async fn place_limit(&self, e: &crate::PendingEntry) -> Result<()> {
        let Broker::Venue { v, .. } = self else { return Ok(()) };
        let cl = trader_exec::det_cloid("paper-limit", &e.coin, e.news_id);
        v.place_limit(&e.coin, e.side == "long", e.size, e.limit, cl).await
    }

    /// Заявка входа ещё на бирже? По детерминированному cloid. Local → false.
    pub async fn limit_on_book(&self, e: &crate::PendingEntry) -> Result<bool> {
        let Broker::Venue { v, .. } = self else { return Ok(false) };
        let cl = trader_exec::det_cloid("paper-limit", &e.coin, e.news_id).to_string();
        Ok(v.open_order_cloids().await?.contains(&cl))
    }

    /// Снять наши ордера по монете (maker-заявки входа). ВНИМАНИЕ: отмена
    /// по монете заденет и висящие стоп-триггеры других позиций той же
    /// монеты — поэтому после отмены триггеры по журналу восстанавливаем
    /// (иначе окно без страховки до следующего amend трейлинга).
    pub async fn cancel_limits(&self, store: &Store, coin: &str) -> Result<()> {
        let Broker::Venue { v, .. } = self else { return Ok(()) };
        v.cancel_coin_orders(coin).await?;
        for pos in store.get_open_positions()?.into_iter().filter(|p| p.coin == coin) {
            if let Err(e) = v.place_stop(&pos.coin, pos.side == "long", pos.size_btc,
                                         pos.stop_price, trader_exec::gen_cloid()).await {
                let _ = store.log_event("warn", "paper",
                    &format!("{coin}: стоп-триггер не восстановлен после cancel — {e:#}"));
            }
        }
        Ok(())
    }

    /// Maker-заявка исполнилась: нетто площадки по монете выросло на ~size,
    /// а журнал эту запись ещё не внёс. Возвращает фактический размер фила.
    /// Любой ненулевой фил возвращаем: остаток отменяет вызывающий код,
    /// затем фактический размер попадает в журнал и получает reduce-only стоп.
    pub async fn limit_fill_size(&self, store: &Store,
                                 e: &crate::PendingEntry) -> Result<Option<Decimal>> {
        let Broker::Venue { v, .. } = self else { return Ok(None) };
        let on_venue = v.exchange_positions().await?
            .into_iter().find(|(c, _)| c == &e.coin)
            .map(|(_, s)| s).unwrap_or(Decimal::ZERO);
        // нетто журнала по монете (все открытые позиции; эта запись ещё не в нём)
        let j_net: Decimal = store.get_open_positions()?.into_iter()
            .filter(|p| p.coin == e.coin)
            .map(|p| if p.side == "long" { p.size_btc } else { -p.size_btc })
            .sum();
        let delta = if e.side == "long" { on_venue - j_net } else { j_net - on_venue };
        Ok(if fill_detected(delta, e.size) { Some(delta) } else { None })
    }

    /// Фил maker-заявки → журнал + стоп-триггер. Цена входа = лимит заявки
    /// (пост-онли исполняется по лимиту или лучше; точный avgPx заявки не
    /// читаем — честная аппроксимация, факт PnL всё равно по mark при закрытии).
    pub async fn confirm_limit_fill(&self, store: &Store,
                                    e: &crate::PendingEntry, size: Decimal) -> Result<()> {
        store.open_position(&e.coin, &e.side, e.limit, size, e.stop, e.tp)?;
        if let Broker::Venue { v, .. } = self {
            if let Err(err) = v.place_stop(&e.coin, e.side == "long", size, e.stop,
                                           trader_exec::gen_cloid()).await {
                let _ = store.log_event("warn", "paper",
                    &format!("{}: стоп-триггер не встал после maker-фила — {err:#}", e.coin));
            }
        }
        Ok(())
    }

    /// Сверка журнала с площадкой (каждый тик в venue-режиме):
    /// - журнал открыт, на площадке плоско → закрыла триггер/ADL/ликвидация:
    ///   закрываем журнал фактом mark, причина по ближайшему уровню. Проверка
    ///   journal-net здесь НЕ нужна: плоская площадка обязана закрыть даже
    ///   ненулевой журнал (инцидент BTC 15.12);
    ///   ни стоп, ни TP не достигнут → ADL: блок переоткрытия (adl_suppressed,
    ///   тот же механизм, что exec, — таблица общая).
    /// - стороны/размеры разошлись или есть сирота → manual mismatch: новые
    ///   входы замораживаются, но снапшот и ведение остальных позиций идут.
    /// Возвращает (mismatch, фактические позиции площадки).
    pub async fn reconcile(&self, store: &Store)
        -> Result<(bool, Vec<(String, Decimal)>)> {
        let Broker::Venue { v, name } = self else { return Ok((false, Vec::new())); };
        let venue = v.exchange_positions().await?;
        let journal = store.get_open_positions()?;
        let pending = store.load_pending_limits()?;
        let mut mismatch = false;
        // нетто журнала ПО МОНЕТЕ: площадка неттит, журнал ведёт позиции
        // поштучно — сравнивать поштучно с нетто = ложные warning'и
        // (0.005 + 0.010 + 0.010 = 0.0258 vs нетто 0.0258 — всё сошлось).
        let mut journal_net: std::collections::HashMap<String, Decimal> =
            std::collections::HashMap::new();
        for p in &journal {
            *journal_net.entry(p.coin.clone()).or_default() +=
                if p.side == "long" { p.size_btc } else { -p.size_btc };
        }

        for pos in &journal {
            let on_venue = venue.iter().find(|(c, _)| c == &pos.coin)
                .map(|(_, s)| *s).unwrap_or(Decimal::ZERO);
            let j_net = journal_net.get(&pos.coin).copied().unwrap_or(Decimal::ZERO);
            if flat_position_should_close(on_venue) {
                let mark = store.latest_price(&pos.coin)?.unwrap_or(pos.entry_price);
                let reason = close_reason(&pos.side, mark, pos.stop_price, pos.tp_price);
                if reason == "adl" {
                    let _ = store.set_adl_suppressed(name, &pos.coin);
                    let _ = store.log_event("critical", "paper",
                        &format!("{}: позиция исчезла с площадки мимо стопа/TP (ADL/ликвидация?) — переоткрытие запрещено до ручного разбора", pos.coin));
                }
                // PnL журнально честный: mark − комиссии − funding
                let fees = (pos.entry_price + mark) * pos.size_btc * dec(trader_paper_fee());
                let pnl = crate::unrealized(pos, mark) - fees - pos.funding_accrued;
                store.close_position(pos.id, mark, pnl, fees, reason)?;
                let _ = v.cancel_coin_orders(&pos.coin).await;
                let _ = store.log_event("info", "paper",
                    &format!("reconcile close {reason} {} {} pnl={pnl:.2} (mark={mark:.2})", pos.coin, pos.side));
            } else {
                // Противоположная сторона — всегда critical; размер — warn.
                // Любое такое состояние замораживает новые входы до разбора.
                let sign_mismatch = on_venue != Decimal::ZERO && j_net != Decimal::ZERO
                    && ((on_venue > Decimal::ZERO) != (j_net > Decimal::ZERO));
                let diff = (on_venue - j_net).abs();
                let size_mismatch = j_net.abs() > Decimal::new(1, 10)
                    && diff > j_net.abs() * dec(0.10);
                if sign_mismatch || size_mismatch {
                    mismatch = true;
                    let level = if sign_mismatch { "critical" } else { "warn" };
                    let suffix = if sign_mismatch {
                        " — стороны не совпадают, новые входы заморожены"
                    } else {
                        " — расхождение >10%, новые входы заморожены"
                    };
                    let _ = store.log_event(level, "paper",
                        &format!("{}: журнал(нетто) {} vs площадка {}{}",
                                 pos.coin, j_net, on_venue, suffix));
                }
            }
        }
        // Сирота на площадке: позиция есть, журнала нет. Если по монете есть
        // наш pending-limit, это ожидаемый maker-фил до confirm_limit_fill,
        // а не ручная позиция (14.12: ложный critical за 6с до записи журнала).
        for (coin, sz) in &venue {
            if sz.abs() >= Decimal::new(1, 10)
                && !journal.iter().any(|p| p.coin == *coin)
                && !pending_fill_expected(coin, &pending) {
                mismatch = true;
                let _ = store.log_event("critical", "paper",
                    &format!("{coin}: позиция {sz} на площадке без журнальной записи — новые входы заморожены до ручного разбора"));
            }
        }
        Ok((mismatch, venue))
    }
}

/// Причина закрытия по факту mark: ближайший достигнутый уровень,
/// иначе "adl" (ни стоп, ни TP не тронуты, а позиция исчезла).
fn close_reason(side: &str, mark: Decimal, stop: Decimal, tp: Decimal) -> &'static str {
    match side {
        "long" => if mark <= stop { "stop" } else if mark >= tp { "tp" } else { "adl" },
        _ => if mark >= stop { "stop" } else if mark <= tp { "tp" } else { "adl" },
    }
}

fn trader_paper_fee() -> f64 { crate::TAKER_FEE }

/// Плоская площадка обязана закрывать журнальную позицию независимо от
/// journal-net. До 15.12 ненулевой journal-net превращал фактический стоп BTC
/// в бесконечный warning, а закрытие в SQLite не происходило.
fn flat_position_should_close(venue_signed: Decimal) -> bool {
    venue_signed.abs() < Decimal::new(1, 10)
}

#[derive(Debug, PartialEq)]
enum ExitPlan {
    /// Позиции на площадке нет: журнал можно закрыть по оценке/reconcile.
    Flat,
    /// Фактическая позиция того же направления покрывает журнальный выход.
    Close(Decimal),
    /// Стороны разошлись или факта меньше журнального размера: ордер опасен.
    Mismatch,
    /// Стороны совпадают, но HL отклонит нотионал <$10.
    Dust,
}

/// Безопасный план выхода. Запрещает главный сценарий 15.12: «закрыть»
/// журнальный short рыночной покупкой, когда на площадке уже нет такого
/// short или она вообще стала long. Reduce-only ордер — вторая линия защиты.
fn exit_plan(pos: &PositionRow, venue_signed: Decimal, px: Decimal) -> ExitPlan {
    if flat_position_should_close(venue_signed) { return ExitPlan::Flat; }
    let journal_signed = signed(&pos.side, pos.size_btc);
    let same_side = (venue_signed > Decimal::ZERO) == (journal_signed > Decimal::ZERO);
    if !same_side || venue_signed.abs() < pos.size_btc { return ExitPlan::Mismatch; }
    if below_min_order(pos.size_btc, px) { return ExitPlan::Dust; }
    ExitPlan::Close(pos.size_btc)
}

#[derive(Debug, PartialEq)]
enum StopPlan {
    /// Ставить нечего: плоская площадка обрабатывается reconcile.
    Flat,
    /// Фактического направления недостаточно для журнального стопа.
    Mismatch,
    /// Стоп нужен логически, но биржа отклонит нотионал <$10.
    Dust,
    /// Фактическая позиция совпадает и покрывает журнальный стоп.
    Place,
}

fn stop_plan(pos: &PositionRow, venue_signed: Decimal, mark: Decimal) -> StopPlan {
    if flat_position_should_close(venue_signed) { return StopPlan::Flat; }
    let journal_signed = signed(&pos.side, pos.size_btc);
    let same_side = (venue_signed > Decimal::ZERO) == (journal_signed > Decimal::ZERO);
    if !same_side || venue_signed.abs() < pos.size_btc { return StopPlan::Mismatch; }
    if below_min_order(pos.size_btc, mark) { return StopPlan::Dust; }
    StopPlan::Place
}

fn below_min_order(size: Decimal, px: Decimal) -> bool {
    size > Decimal::ZERO && px > Decimal::ZERO && size * px < dec(10.0)
}

/// HL сообщает минимальный нотионал текстом, отдельного кода у SDK нет.
fn is_min_order_value(e: &anyhow::Error) -> bool {
    format!("{e:#}").to_lowercase().contains("minimum value")
}

/// Повторяющаяся пыль не должна забивать events каждые 20с; одно объяснение
/// на позицию/класс ошибки за процесс, дальше состояние видно в health.
fn log_position_once(store: &Store, id: i64, kind: &str, level: &str, message: &str) {
    static LOGGED: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    let mut seen = LOGGED
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
        .lock().unwrap();
    if seen.insert(format!("{id}:{kind}")) {
        let _ = store.log_event(level, "paper", message);
    }
}

/// Дубль cloid (ордер с таким client-order-id уже принят биржей).
/// HL отвечает ошибкой со словом «duplicate» — повтор после таймаута,
/// дошедший до биржи, так и помечается. Иначе — транспортная ошибка.
fn is_duplicate(e: &anyhow::Error) -> bool {
    format!("{e:#}").to_lowercase().contains("duplicate")
}

/// Позиция по монете с нашим pending-limit ожидает журнальное подтверждение
/// в том же тике; это не повод для critical «сирота».
fn pending_fill_expected(coin: &str, pending: &[trader_store::PendingLimitRow]) -> bool {
    pending.iter().any(|p| p.coin == coin)
}

/// Любой ненулевой фил признаём: остаток заявки будет отменён, а фактический
/// размер сразу получит стоп. Порог 90% оставлял малую позицию без страховки.
fn fill_detected(delta: Decimal, size: Decimal) -> bool {
    size > Decimal::ZERO && delta > Decimal::ZERO
}

/// OID совпадающих по канону HL стопов: первый оставляем, остальные — дубли.
fn matching_stop_oids(existing: &[(u64, Decimal, Decimal)], stop: Decimal, size: Decimal) -> Vec<u64> {
    existing.iter().filter(|(_, px, sz)| *px == stop && *sz == size)
        .map(|(oid, _, _)| *oid).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use trader_core::dec;

    #[test]
    fn close_reason_picks_nearest_level_or_adl() {
        // лонг: ниже стопа — стоп; выше TP — тейк; между — ADL
        assert_eq!(close_reason("long", dec(46000.0), dec(47000.0), dec(49000.0)), "stop");
        assert_eq!(close_reason("long", dec(49500.0), dec(47000.0), dec(49000.0)), "tp");
        assert_eq!(close_reason("long", dec(48000.0), dec(47000.0), dec(49000.0)), "adl");
        // шорт зеркально
        assert_eq!(close_reason("short", dec(49500.0), dec(49000.0), dec(47000.0)), "stop");
        assert_eq!(close_reason("short", dec(46500.0), dec(49000.0), dec(47000.0)), "tp");
        assert_eq!(close_reason("short", dec(48000.0), dec(49000.0), dec(47000.0)), "adl");
    }

    #[test]
    fn signed_direction() {
        assert_eq!(signed("long", dec(0.5)), dec(0.5));
        assert_eq!(signed("short", dec(0.5)), dec(-0.5));
    }

    #[test]
    fn any_nonzero_fill_is_accepted() {
        // Инцидент 09.12: 0.31 из 17.08 оставались без журнала и стопа.
        assert!(fill_detected(dec(0.10), dec(0.10)));
        assert!(fill_detected(dec(0.0001), dec(0.10)));
        // Ноль/отрицательная дельта и дегенеративный size — не фил.
        assert!(!fill_detected(dec(0.0), dec(0.10)));
        assert!(!fill_detected(dec(0.10), dec(0.0)));
        assert!(!fill_detected(dec(-0.05), dec(0.10)));
    }

    #[test]
    fn pending_fill_is_not_an_orphan_position() {
        // Регрессия 14.12: reconcile успевал увидеть фил до журнальной записи.
        let pending = vec![trader_store::PendingLimitRow {
            news_id: 1, coin: "BTC".into(), side: "long".into(),
            limit: dec(47000.0), size: dec(0.00193), stop: dec(46813.0),
            tp: dec(49047.0), expires: 1,
        }];
        assert!(pending_fill_expected("BTC", &pending));
        assert!(!pending_fill_expected("ETH", &pending));
        assert!(!pending_fill_expected("BTC", &[]));
    }

    #[test]
    fn flat_venue_closes_even_nonzero_journal_net() {
        // Регрессия 15.12: BTC закрылся биржевым стопом, но journal-net был
        // -0.02408, поэтому reconcile оставлял позицию открытой навсегда.
        assert!(flat_position_should_close(Decimal::ZERO));
        assert!(!flat_position_should_close(dec(-0.02408)));
    }

    fn incident_pos(side: &str, size: Decimal) -> PositionRow {
        PositionRow { id: 38, opened_at: 0, coin: "ETH".into(), side: side.into(),
            entry_price: dec(1386.04), size_btc: size, stop_price: dec(1369.76),
            tp_price: dec(1422.57), peak_price: None, funding_accrued: Decimal::ZERO }
    }

    #[test]
    fn exit_plan_never_flips_mismatched_position() {
        // Инцидент 15.12: buy 0.2174 «на закрытие» при venue short 0.0022
        // превратился в неучтённый long 0.2152. Такой выход запрещён.
        let big_short = incident_pos("short", dec(0.2174));
        assert_eq!(exit_plan(&big_short, dec(-0.0022), dec(1386.03)), ExitPlan::Mismatch);
        let dust_short = incident_pos("short", dec(0.0022));
        assert_eq!(exit_plan(&dust_short, dec(0.2152), dec(1386.03)), ExitPlan::Mismatch);
        assert_eq!(exit_plan(&dust_short, dec(-0.0022), dec(1386.03)), ExitPlan::Dust);
        assert_eq!(exit_plan(&big_short, Decimal::ZERO, dec(1386.03)), ExitPlan::Flat);
        assert_eq!(exit_plan(&big_short, dec(-0.2174), dec(1386.03)),
                   ExitPlan::Close(dec(0.2174)));
    }

    #[test]
    fn stop_plan_matches_venue_and_skips_dust() {
        let dust_short = incident_pos("short", dec(0.0022));
        assert_eq!(stop_plan(&dust_short, dec(-0.0022), dec(1386.03)), StopPlan::Dust);
        assert_eq!(stop_plan(&dust_short, dec(0.2152), dec(1386.03)), StopPlan::Mismatch);
        assert_eq!(stop_plan(&dust_short, Decimal::ZERO, dec(1386.03)), StopPlan::Flat);
        let normal_short = incident_pos("short", dec(0.2174));
        assert_eq!(stop_plan(&normal_short, dec(-0.2174), dec(1386.03)), StopPlan::Place);
    }

    #[test]
    fn minimum_value_error_is_classified() {
        assert!(is_min_order_value(&anyhow::anyhow!("Order must have minimum value of $10")));
        assert!(!is_min_order_value(&anyhow::anyhow!("connection timed out")));
    }

    #[test]
    fn ensure_stop_keeps_one_and_marks_duplicates() {
        let existing = vec![(42, dec(58.347), dec(17.08)),
                            (43, dec(58.347), dec(17.08)),
                            (44, dec(58.0), dec(17.08))];
        assert_eq!(matching_stop_oids(&existing, dec(58.347), dec(17.08)), vec![42, 43]);
        assert!(matching_stop_oids(&existing, dec(58.347), dec(0.31)).is_empty());
        assert!(matching_stop_oids(&[], dec(58.347), dec(17.08)).is_empty());
    }
}
