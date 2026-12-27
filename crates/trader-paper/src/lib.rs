//! trader-paper: бумажная торговля (этап 2).
//! Сигналы сентимента → риск-спека → виртуальные позиции по реальным ценам HL.
//! Мультипозиции: несколько монет (BTC/ETH/SOL) и до max_per_coin на монету.
//! Стоп = ATR(14) 1h × mult; фильтры: EMA-тренд, funding, свежесть тика,
//! лимиты позиций и суммарной экспозиции. Комиссии тейкера 0,045% на сторону.
//! Деньги — виртуальные; цены — настоящие. Всё в журнал (SPECS §2).

use anyhow::Result;
use std::sync::Arc;
use std::time::Duration;
use trader_core::{dec, dec_f64, now_ts, Config, Decimal};
use trader_store::{PositionRow, Store};
use tracing::{info, warn, debug};

pub const TAKER_FEE: f64 = 0.00045; // 0,045% за сторону (базовый тир HL)
/// Индикаторы старше 3 часов считаются недоступными → fallback на stop_pct.
const INDICATOR_MAX_AGE: i64 = 3 * 3600;
/// Единый предел свежести цены для входов, отложенных лимитов и ведения позиций.
const MARKET_MAX_AGE: i64 = 90;
/// Верхняя граница тика: SDK HL не даёт сквозного дедлайна, поэтому без неё
/// один зависший user_state останавливал весь движок бесконечно (09.12).
const PAPER_TICK_TIMEOUT: Duration = Duration::from_secs(120);

/// Цена, пригодная для торгового решения. Старый тик можно показывать на
/// дашборде с его возрастом, но нельзя использовать для ордера или стопа.
fn fresh_mark_price(store: &Store, coin: &str) -> Result<Option<Decimal>> {
    let Some((price, ts)) = store.latest_price_ts(coin)? else { return Ok(None) };
    Ok((now_ts() - ts <= MARKET_MAX_AGE).then_some(price))
}

enum TickOutcome {
    Done(Result<()>),
    Timeout,
}

/// Обёртка вынесена отдельно, чтобы регрессионный тест проверял именно боевой
/// дедлайн, а supervisor по-прежнему отвечал только за паники/завершение run.
async fn await_tick<F>(future: F) -> TickOutcome
where F: std::future::Future<Output = Result<()>> {
    await_tick_with_deadline(future, PAPER_TICK_TIMEOUT).await
}

async fn await_tick_with_deadline<F>(future: F, deadline: Duration) -> TickOutcome
where F: std::future::Future<Output = Result<()>> {
    match tokio::time::timeout(deadline, future).await {
        Ok(result) => TickOutcome::Done(result),
        Err(_) => TickOutcome::Timeout,
    }
}

/// Торговый режим: параметры риска на текущую ситуацию. Всё детерминированно.
#[derive(Debug, Clone, PartialEq)]
pub struct ModeParams {
    pub name: &'static str,
    pub risk_pct: f64,
    pub min_conf: f64,
    pub max_positions: usize,
    pub max_per_coin: usize,
}

/// Параметры режима по имени. Ручной оверрайд владельца и автовыбор
/// используют одни и те же профили.
fn mode_params(name: &'static str, p: &trader_core::PaperConfig) -> ModeParams {
    match name {
        "defensive" => ModeParams { name: "defensive", risk_pct: (p.risk_pct / 2.0).max(0.5),
            min_conf: (p.min_confidence + 0.1).min(0.85), max_positions: 3,
            max_per_coin: 1 },
        "aggressive" => ModeParams { name: "aggressive", risk_pct: p.risk_pct * 1.5,
            min_conf: (p.min_confidence - 0.05).max(0.5),
            max_positions: p.max_positions, max_per_coin: (p.max_per_coin + 1).min(3) },
        _ => ModeParams { name: "normal", risk_pct: p.risk_pct,
            min_conf: p.min_confidence, max_positions: p.max_positions,
            max_per_coin: p.max_per_coin },
    }
}

/// Автовыбор режима (этап 2, по запросу владельца):
/// - DEFENSIVE: эквити ниже базы (мы в минусе) или просадка от пика > 3%.
///   Спокойнее: меньше риск, выше порог сигнала, без пирамиды.
/// - AGGRESSIVE: только на заработанное — эквити ≥ базы +2%, серия ≥ 2 побед,
///   эквити у пика (просадка < 1%). Больше риск, шире вход.
/// - NORMAL: базовый профиль из конфига.
/// Жёсткие стопы/дневной стоп-предел режимом НЕ переопределяются никогда.
fn choose_mode(equity: f64, base: f64, peak: f64, win_streak: i64,
               adaptive: bool, p: &trader_core::PaperConfig) -> ModeParams {
    if !adaptive || equity <= 0.0 || base <= 0.0 { return mode_params("normal", p); }
    if equity < base || (peak > 0.0 && equity < peak * 0.97) {
        return mode_params("defensive", p);
    }
    if equity >= base * 1.02 && win_streak >= 2 && equity >= peak * 0.99 {
        return mode_params("aggressive", p);
    }
    mode_params("normal", p)
}

/// Отложенный лимитный вход (maker-first, SPECS §4/ранбук этапа 3).
/// Живёт в памяти движка: рестарт теряет неисполненные лимиты — приемлемо
/// для бумаги (сигнал уже имеет approved-intent и повторно не обработается).
/// В venue-режиме (ADR-0008) по лимиту стоит РЕАЛЬНАЯ пост-онли заявка на
/// бирже (cloid детерминирован: paper-limit|coin|news_id — рестарт её видит
/// и не дублирует); касание по фиду — только фолбэк-путь, если заявку
/// биржа отклонила.
#[derive(Debug, Clone)]
pub(crate) struct PendingEntry {
    pub news_id: i64,
    pub coin: String,
    pub side: String,
    pub limit: Decimal,
    pub size: Decimal,
    pub stop: Decimal,
    pub tp: Decimal,
    pub expires: i64,
}

/// Лимит исполняется касанием: лонг — цена упала до лимита, шорт — выросла.
fn limit_filled(side: &str, limit: Decimal, mark: Decimal) -> bool {
    if side == "long" { mark <= limit } else { mark >= limit }
}

/// Fallback по TTL лимита: вход по рынку оправдан, только если цена ушла
/// против входа не больше 0.25R — дрейф ещё жив. Дальше — погоня за ценой,
/// пропускаем (сигнал 05:52 06.12: шорт-лимит +0.2% при падении BTC не взялся,
/// сильнейший сигнал дня ушёл без позиции).
fn fallback_ok(side: &str, limit: Decimal, mark: Decimal, r0: Decimal) -> bool {
    // неисполненный лонг-лимит: цена выше лимита (покупка дороже — хуже);
    // неисполненный шорт-лимит: цена ниже лимита (продажа дешевле — хуже)
    let worse = if side == "long" { mark - limit } else { limit - mark };
    worse.max(Decimal::ZERO) <= dec(0.25) * r0
}

/// F&G-модулятор (SPECS §4): extreme fear + шорт / extreme greed + лонг —
/// толпа уже стоит в такой позиции, размер режем. extreme ≤ 0 = выключен.
fn fng_size_factor(is_long: bool, fng: Option<i64>, extreme: i64, mult: f64) -> f64 {
    if extreme <= 0 { return 1.0; }
    let Some(f) = fng else { return 1.0 };
    let crowded = if is_long { f >= 100 - extreme } else { f <= extreme };
    if crowded { mult.clamp(0.1, 1.0) } else { 1.0 }
}

pub mod backtest;
pub mod venue;

pub async fn run(cfg: Config, store: Arc<Store>, wake: Arc<tokio::sync::Notify>) {
    let p = cfg.paper.clone();
    info!(equity = p.start_equity, risk = p.risk_pct, "paper-движок запущен");
    let _ = store.log_event("info", "paper",
        &format!("started: equity={} risk={}% stop=ATR×{}(fallback {}%) rr={} max_pos={} per_coin={}",
                 p.start_equity, p.risk_pct, p.atr_mult, p.stop_pct, p.rr,
                 p.max_positions, p.max_per_coin));
    let _ = store.heartbeat("paper"); // старт отмечаем до сетевого connect

    // Брокер исполнения (ADR-0008): sqlite = песочница (дефолт), venue =
    // прямая торговля на площадке. Движок решений один и тот же.
    let broker: venue::Broker = if p.portfolio_backend == "venue" {
        // защита от двойного исполнения: зеркало exec и venue-брокер
        // одновременно = два исполнителя одних решений
        if cfg.exec.enabled && cfg.exec.mirror_paper {
            let _ = store.log_event("critical", "paper",
                "paper.portfolio_backend=venue при exec.mirror_paper=true — \
                 два исполнителя одних решений. Выключи зеркало (exec.mirror_paper=false). \
                 Движок припаркован.");
            loop { tokio::time::sleep(Duration::from_secs(3600)).await; }
        }
        // Connect тоже может зависнуть в SDK ДО первого тика (живой инцидент
        // при перезапуске 09.12). Ошибка/таймаут → выходим в supervisor,
        // который перезапустит подключение с backoff, а не паркуемся навсегда.
        match tokio::time::timeout(Duration::from_secs(30),
            venue::Broker::venue(&cfg.exec.secrets_path, cfg.exec.testnet)).await {
            Ok(Ok(b)) => {
                let _ = store.log_event("info", "paper",
                    "venue-брокер подключён: решения исполняются на площадке (ADR-0008)");
                b
            }
            Ok(Err(e)) => {
                let _ = store.log_event("error", "paper",
                    &format!("venue-брокер не подключился: {e:#}. Перезапуск через supervisor."));
                return;
            }
            Err(_) => {
                let _ = store.log_event("error", "paper",
                    "venue-брокер: connect превысил 30с. Перезапуск через supervisor.");
                return;
            }
        }
    } else {
        venue::Broker::Local
    };
    let broker = &broker;

    // очередь лимитов переживает рестарт (миграция 0016): восстанавливаем
    let mut pending: Vec<PendingEntry> = store.load_pending_limits()
        .unwrap_or_default().into_iter().map(|r| PendingEntry {
            news_id: r.news_id, coin: r.coin, side: r.side, limit: r.limit,
            size: r.size, stop: r.stop, tp: r.tp, expires: r.expires,
        }).collect();
    if !pending.is_empty() {
        let _ = store.log_event("info", "paper",
            &format!("восстановлено {} отложенных лимитов после рестарта", pending.len()));
    }
    loop {
        // Отдельный heartbeat цикла: health отличает живой процесс от свежего
        // снапшота. Если тик зависнет, heartbeat тоже перестанет обновляться.
        let _ = store.heartbeat("paper");
        match await_tick(tick(&cfg, &store, broker, &mut pending)).await {
            TickOutcome::Done(Ok(())) => {}
            TickOutcome::Done(Err(e)) => {
                warn!(error = %e, "paper tick failed");
                let _ = store.log_event("warn", "paper", &format!("{e:#}"));
            }
            TickOutcome::Timeout => {
                warn!("paper tick превысил 120с — future отменён, следующий тик");
                let _ = store.log_event("error", "paper",
                    "paper tick превысил 120с (вероятно, завис SDK HL); future отменён, следующий тик");
            }
        }
        // тик раз в 20с, но ручные действия владельца (смена режима,
        // HALT) будят движок мгновенно через Notify из дашборда
        tokio::select! {
            _ = wake.notified() => {}
            _ = tokio::time::sleep(Duration::from_secs(20)) => {}
        }
    }
}

/// Нереализованный PnL позиции по текущей цене её монеты.
pub fn unrealized(pos: &PositionRow, mark: Decimal) -> Decimal {
    if pos.side == "long" { (mark - pos.entry_price) * pos.size_btc }
    else { (pos.entry_price - mark) * pos.size_btc }
}

/// Первая монета из assets сигнала, разрешённая в конфиге (["BTC"] → "BTC").
pub fn pick_coin<'a>(assets: &str, coins: &'a [String]) -> Option<&'a str> {
    let a = assets.to_uppercase();
    coins.iter().map(|c| c.as_str())
        .find(|c| a.contains(&format!("\"{c}\"")))
}

/// Трейлинг-стоп. Вход: сторона, вход, текущий стоп, неподвижный TP, пик, цена,
/// rr, активация в R. Выход: Some((новый_пик, новый_стоп)) если стоп надо
/// ужесточить. R0 восстанавливается из TP: |tp-entry|/rr (TP не двигается).
/// На активации (+1R) стоп встаёт ровно в безубыток; дальше следует за пиком.
pub fn trailing_update(side: &str, entry: Decimal, stop: Decimal, tp: Decimal,
                   peak: Option<Decimal>, mark: Decimal, rr: f64, activate_r: f64)
    -> Option<(Decimal, Decimal)>
{
    let peak0 = peak.unwrap_or(entry);
    let new_peak = if side == "long" { peak0.max(mark) } else { peak0.min(mark) };
    let r0 = (tp - entry).abs() / dec(rr.max(0.01));
    if r0 <= Decimal::ZERO { return None; }
    let profit_dist = if side == "long" { new_peak - entry } else { entry - new_peak };
    if profit_dist < dec(activate_r) * r0 { return None; }
    let trail = if side == "long" { new_peak - r0 } else { new_peak + r0 };
    let new_stop = if side == "long" { stop.max(trail) } else { stop.min(trail) };
    if new_stop != stop { Some((new_peak, new_stop)) } else { None }
}

/// Комиссионный гейт (SPECS §5): вход оправдан, только если ожидаемый ход
/// до TP превышает полные издержки круга в mult раз. Сделка с меньшим ходом —
/// математически убыточна к издержкам даже при правильном направлении.
/// Издержки круга: комиссии тейкера на вход и выход + проскальзывание на
/// обе стороны + |funding| за ожидаемое время удержания. mult ≤ 0 = гейт выключен.
pub fn cost_gate_passes(expected_move_pct: f64, funding_abs: f64, hold_hours: f64,
                    slippage_bps: f64, mult: f64) -> bool {
    if mult <= 0.0 { return true; }
    let round_trip = 2.0 * TAKER_FEE + 2.0 * slippage_bps / 10000.0
        + funding_abs * hold_hours.max(0.0);
    expected_move_pct > mult * round_trip
}

/// Цена выхода. Стоп: по рынку (mark) — гэп через стоп честно даёт худшую
/// цену. Тейк: клампим к уровню — тик раз в 20с, mark может быть далеко за
/// TP, а триггер-ордер на бирже исполнился бы у уровня. Без клампа бумажный
/// PnL тейков систематически завышен (сделка #1 закрылась «лучше тейка»).
pub fn exit_price(side: &str, mark: Decimal, tp: Decimal, hit_tp: bool) -> Decimal {
    if !hit_tp { return mark; }
    if side == "long" { mark.min(tp) } else { mark.max(tp) }
}

/// Цена исполнения с проскальзыванием: лонг покупает дороже, шорт продаёт
/// дешевле; на выходе знак обратный. bps = базисные пункты.
pub fn apply_slippage(price: Decimal, is_long: bool, is_entry: bool, bps: f64) -> Decimal {
    let s = dec(bps / 10000.0);
    let worse = if is_entry { is_long } else { !is_long };
    if worse { price * (Decimal::ONE + s) } else { price * (Decimal::ONE - s) }
}

async fn tick(cfg: &Config, store: &Store, broker: &venue::Broker,
              pending: &mut Vec<PendingEntry>) -> Result<()> {
    let p = &cfg.paper;
    let coins = &cfg.market.coins;

    // 0. Funding-начисления по открытым позициям (07.12: funding был только
    // в cost gate, но не в PnL — бумага была оптимистичнее биржи). Long
    // платит при rate>0, short — при rate<0; накопленное вычитается из PnL
    // при закрытии и из эквити на открытой. Нет данных funding → не начисляем
    // (None ≠ 0).
    static LAST_FUND_TS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let now = now_ts();
    let prev = LAST_FUND_TS.swap(now, std::sync::atomic::Ordering::Relaxed);
    let dt = if prev == 0 { 0 } else { (now - prev).clamp(0, 86400) };
    if dt > 0 {
        for pos in store.get_open_positions()? {
            let Some(rate) = store.latest_indicator(&pos.coin).ok().flatten()
                .and_then(|i| i.funding) else { continue };
            if rate == 0.0 { continue; }
            let notional = (pos.entry_price * pos.size_btc).abs();
            let sign = if pos.side == "long" { Decimal::ONE } else { -Decimal::ONE };
            let cost = dec(rate) * notional * dec(dt as f64 / 3600.0) * sign;
            if cost != Decimal::ZERO {
                store.update_funding_accrued(pos.id, pos.funding_accrued + cost)?;
            }
        }
    }

    // 0.5 venue-режим: сверка журнала с площадкой (триггер сработал/ADL/
    // ликвидация — журнал закрываем фактом mark до оценки уровней). Mismatch
    // не обрывает тик: снапшот обязан писаться, но новые входы блокируются.
    let mut venue_degraded = false;
    let venue_positions = if broker.is_venue() {
        let (mismatch, positions) = broker.reconcile(store).await?;
        venue_degraded = mismatch;
        positions
    } else { Vec::new() };

    // 1. Все открытые позиции: трейлинг-стоп, затем проверка стопа/тейка.
    // Биржевой reduce-only стоп продолжает страховать позицию; локальные
    // действия по устаревшей цене запрещены.
    for pos in store.get_open_positions()? {
        // Стоп проверяем даже при протухшем ценовом фиде: его наличие не
        // должно зависеть от того, смогли ли мы вычислить трейлинг. Ошибка
        // одной позиции не должна гасить снапшоты и ведение остальных.
        if broker.is_venue() {
            if let Err(e) = broker.ensure_stop(store, &pos, &venue_positions).await {
                venue_degraded = true;
                let _ = store.log_event("error", "paper",
                    &format!("{}: ensure-stop не выполнен — {e:#}; новые входы заморожены", pos.coin));
                continue;
            }
        }
        let Some(mark) = fresh_mark_price(store, &pos.coin)? else { continue };

        // Трейлинг-стоп (чистая функция trailing_update, покрыта тестами)
        let mut pos = pos;
        if let Some((new_peak, new_stop)) = trailing_update(
            &pos.side, pos.entry_price, pos.stop_price, pos.tp_price,
            pos.peak_price, mark, p.rr, p.trail_activate_r)
        {
            store.update_trailing(pos.id, new_peak, new_stop)?;
            // venue: подвинуть триггер-страховку на бирже
            if broker.is_venue() {
                if let Err(e) = broker.amend_stop(store, &pos.coin, pos.side == "long",
                                                  pos.size_btc, new_stop).await {
                    let _ = store.log_event("warn", "paper",
                        &format!("{}: трейлинг-стоп не встал на бирже — {e:#}", pos.coin));
                }
            }
            let _ = store.log_event("info", "paper",
                &format!("trail {} {}: stop {:.2} → {:.2} (peak {:.2})",
                         pos.coin, pos.side, pos.stop_price, new_stop, new_peak));
            pos.stop_price = new_stop;
            pos.peak_price = Some(new_peak);
        }

        let hit_stop = if pos.side == "long" { mark <= pos.stop_price } else { mark >= pos.stop_price };
        let hit_tp = if pos.side == "long" { mark >= pos.tp_price } else { mark <= pos.tp_price };
        if hit_stop || hit_tp {
            let reason = if hit_stop { "stop" } else { "tp" };
            // выход: стоп — по рынку (гэп честно хуже), тейк — кламп к уровню;
            // проскальзывание в обе стороны (лонг продаёт дешевле, шорт дороже).
            // hit_stop приоритетнее: трейлинг мог за тик утащить стоп за TP —
            // тогда reason="stop" и цена по рынку, а не кламп к TP.
            let est_exit = apply_slippage(
                exit_price(&pos.side, mark, pos.tp_price, hit_tp && !hit_stop),
                pos.side == "long", false, p.slippage_bps);
            // venue: реальный reduce-only выход, фактическая цена; Local —
            // оценка. None = mismatch/dust: журнал не закрываем, тик идёт дальше.
            let exit = match broker.exit(store, &pos, est_exit, reason).await {
                Ok(Some(px)) => px,
                Ok(None) => continue,
                Err(e) => {
                    venue_degraded = true;
                    let _ = store.log_event("error", "paper",
                        &format!("{}: выход {} {} не выполнен — {e:#}; новые входы заморожены",
                                 pos.coin, pos.side, pos.size_btc));
                    continue;
                }
            };
            let raw_pnl = unrealized(&pos, exit);
            let fees = (pos.entry_price + exit) * pos.size_btc * dec(TAKER_FEE);
            // net PnL: цена − комиссии − накопленный funding (07.12)
            let pnl = raw_pnl - fees - pos.funding_accrued;
            store.close_position(pos.id, exit, pnl, fees, reason)?;
            info!(coin = %pos.coin, side = %pos.side, pnl = format!("{pnl:.2}"), reason,
                  funding = format!("{:.4}", pos.funding_accrued), "позиция закрыта");
            let _ = store.log_event("info", "paper",
                &format!("close {reason} {} {} pnl={pnl:.2}", pos.coin, pos.side));
        }
    }

    // 2. Снапшот эквити: venue — факт с площадки (single source of truth);
    // Local — закрытый pnl + нереализованный по позициям. Если venue equity
    // недоступен, журнальную оценку НЕ пишем в его кривую: иначе старые
    // sqlite-депозиты создают фиктивный пик и включают ложный dd30 (15.12).
    let venue_eq = match broker.equity().await {
        Ok(eq) => eq,
        Err(e) => {
            venue_degraded = true;
            let _ = store.log_event("error", "paper",
                &format!("venue equity недоступен — {e:#}; снапшот и риск-гейты пропущены, новые входы заморожены"));
            None
        }
    };
    let closed = store.closed_pnl_sum()?;
    let base = dec(p.start_equity) + store.deposits_sum()?;
    let open = store.get_open_positions()?;
    let mut unreal = Decimal::ZERO;
    for pos in &open {
        if let Some(mark) = store.latest_price(&pos.coin)? {
            // эквити честно: ценовой PnL минус накопленный funding (07.12)
            unreal += unrealized(pos, mark) - pos.funding_accrued;
        }
    }
    let fng = store.latest_fng().ok().flatten().map(|f| f.value);
    let btc_mark = store.latest_price("BTC")?.unwrap_or(Decimal::ZERO);
    let pos_total: Decimal = open.iter().map(|x| x.size_btc).sum();
    // venue-эквити — правда (там реальный funding и филы); Local — журнальная
    // оценка. Нет данных с площадки → снапшот отсутствует, а не подставной.
    let eq_now = venue_eq.unwrap_or(base + closed + unreal);
    if should_write_equity_snapshot(broker.is_venue(), venue_eq) {
        store.insert_equity_snapshot_src(eq_now, pos_total, btc_mark, fng, broker.tag())?;
    }

    // 3. Новые сигналы → решения
    let equity = base + closed;
    // дневной стоп-предел: эквити (с учётом нереализованного) упало > N% за 24ч.
    // venue-режим: сайзинг и гейты от ФАКТИЧЕСКОГО эквити площадки,
    // не от журнальной оценки (ADR-0008).
    let current_eq = venue_eq.unwrap_or(equity + unreal);
    // адаптивный режим: параметры риска от эквити, пика и серии побед
    // ручной оверрайд владельца (кнопка в дашборде, data/mode_override.txt):
    // auto/нет файла = автовыбор. Владелец — хозяин риска (ARCHITECTURE),
    // но стопы и дневной стоп-предел оверрайдом не отключаются.
    let mode_override = std::fs::read_to_string(cfg.data_dir.join("mode_override.txt"))
        .ok().map(|s| s.trim().to_lowercase())
        .filter(|m| ["defensive", "normal", "aggressive"].contains(&m.as_str()));
    let manual = mode_override.is_some();
    let eq_source = broker.tag();
    let mode = match &mode_override {
        Some(m) => mode_params(match m.as_str() {
            "defensive" => "defensive", "aggressive" => "aggressive", _ => "normal" }, p),
        None => choose_mode(dec_f64(current_eq), dec_f64(base),
                            dec_f64(store.max_equity_src(eq_source).unwrap_or(current_eq)),
                            store.win_streak().unwrap_or(0), p.adaptive, p),
    };
    let mode_name = mode.name;
    let mode_key = format!("{}|{}", mode_name, if manual { "manual" } else { "auto" });
    let risk_gates_available = should_write_equity_snapshot(broker.is_venue(), venue_eq);
    let daily_stop = if !risk_gates_available { false } else {
        match store.equity_at_or_before_src(now_ts() - 86400, eq_source)? {
            Some(e0) if e0 > Decimal::ZERO => {
                (current_eq - e0) / e0 * Decimal::from(100)
                    <= -dec(p.daily_loss_limit_pct)
            }
            _ => false,
        }
    };
    {
        static LAST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
        let mut last = LAST.lock().unwrap();
        if last.as_deref() != Some(mode_key.as_str()) {
            // файл для дашборда пишем только при смене режима, не каждый тик
            std::fs::write(cfg.data_dir.join("mode.txt"),
                format!("{mode_name}|{:.2}|{:.2}|{}", mode.risk_pct, mode.min_conf,
                        if manual { "manual" } else { "auto" })).ok();
            let _ = store.log_event("info", "paper",
                &format!("режим: {} (риск {}%, min_conf {:.2}){}",
                         mode_name, mode.risk_pct, mode.min_conf,
                         if manual { " [ручной оверрайд]" } else { "" }));
            *last = Some(mode_key);
        }
    }

    // стоп просадки 30% от пика эквити (SPECS §5): полный запрет новых входов.
    // Отложенные лимиты это тоже покрывает (pending_veto ниже). Пик — только
    // своей кривой (venue vs paper, 0022).
    let peak_eq = store.max_equity_src(eq_source).unwrap_or(current_eq);
    let dd30 = risk_gates_available && drawdown_stop(peak_eq, current_eq);
    static DD30_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if dd30 && !DD30_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        let _ = store.log_event("critical", "paper",
            &format!("стоп просадки 30% от пика: эквити {current_eq:.2} от пика {peak_eq:.2} — новые входы запрещены"));
    }
    if !dd30 { DD30_LOGGED.store(false, std::sync::atomic::Ordering::Relaxed); }

    // 2.5 Отложенные лимитные входы: fill по касанию цены или отмена по TTL.
    // На момент fill перепроверяются ВСЕ риск-гейты: HALT, портфель, дневной
    // стоп, лимит сделок/сутки, возраст сигнала (ревью 07.12: раньше fill и
    // fallback обходили daily_loss/max_trades/stale — вход после простоя
    // мог открыться по мёртвому сигналу).
    let mut opened_today = store.positions_opened_since(now_ts() - 86400)?;
    // макро-окно ±5 мин (SPECS §5): high-impact макро-новость только что
    // вышла — новых входов нет ни по сигналам, ни по отложенным лимитам
    let macro_hot = store.latest_news(8)?.iter().any(|n| n.kind.as_deref() == Some("macro")
        && now_ts() - n.published_at <= 300);
    let mut k = 0;
    while k < pending.len() {
        let e = pending[k].clone();
        let sig_age = store.news_published_at(e.news_id)?
            .map(|ts| now_ts() - ts);
        let veto = pending_veto(daily_stop || dd30, opened_today, p.max_trades_per_day,
                                sig_age, p.max_signal_age_secs, macro_hot);
        // Факт maker-фила читаем с площади независимо от ценового фида.
        let venue_fill = if broker.is_venue() {
            broker.limit_fill_size(store, &e).await?
        } else { None };
        // А вот касание и fallback по рынку разрешены только по свежему тику.
        let m = fresh_mark_price(store, &e.coin)?;
        let local_fill = !broker.is_venue()
            && m.map(|mark| limit_filled(&e.side, e.limit, mark)).unwrap_or(false);
        if venue_fill.is_some() || local_fill {
            let open_now = store.get_open_positions()?;
            let on_coin = open_now.iter().filter(|x| x.coin == e.coin).count();
            let halted = cfg.data_dir.join("HALT").exists();
            let limits_bad = open_now.len() >= mode.max_positions || on_coin >= mode.max_per_coin
                || broker.adl_blocked(store, &e.coin)?
                || (broker.is_venue() && venue_eq.map(|q| q < dec(50.0)).unwrap_or(false));
            let blocked_reason = if halted { "HALT".to_string() }
                else if limits_bad { "лимиты портфеля на момент исполнения".to_string() }
                else { veto.unwrap_or("veto").to_string() };
            match pending_fill_action(venue_fill.is_some(), halted || limits_bad || veto.is_some()) {
                // Инцидент 15.12: fill нельзя «отменить» veto — он уже на
                // площадке. Сначала подтверждаем факт и ставим стоп, иначе
                // получаем позицию без журнала/страховки, как BTC 0.01012.
                PendingFillAction::ConfirmVenue => {
                    broker.cancel_limits(store, &e.coin).await?;
                    let Some(fsz) = broker.limit_fill_size(store, &e).await? else {
                        anyhow::bail!("{}: фил исчез во время отмены остатка — ручной разбор", e.coin);
                    };
                    broker.confirm_limit_fill(store, &e, fsz).await?;
                    store.delete_pending_limit(e.news_id)?;
                    opened_today += 1;
                    let action = if e.side == "long" { "open_long" } else { "open_short" };
                    let partial = if fsz < e.size {
                        format!("; принят partial, остаток {:.6} отменён", e.size - fsz)
                    } else { String::new() };
                    let post_veto = if halted || limits_bad || veto.is_some() {
                        format!("; фил был до veto ({blocked_reason})")
                    } else { String::new() };
                    store.insert_intent(e.news_id, action,
                        &format!("maker fill {} {} @ {:.2} size={fsz:.6}{partial}{post_veto}",
                                 e.coin, e.side, e.limit),
                        "approved: maker_fill")?;
                    let _ = store.log_event("info", "paper",
                        &format!("maker fill {} {} @ {:.2} size={fsz:.6}{partial}{post_veto}", e.coin, e.side, e.limit));
                }
                PendingFillAction::Cancel => {
                    // Сначала фактическая отмена на площадке, потом забытие в
                    // SQLite. При ошибке pending остаётся и отмена повторится.
                    if broker.is_venue() { broker.cancel_limits(store, &e.coin).await?; }
                    store.insert_intent(e.news_id, "skip",
                        &format!("лимитный вход {} {} @ {:.2} отменён: {}",
                                 e.coin, e.side, e.limit, blocked_reason),
                        "vetoed: limit_cancelled")?;
                    store.delete_pending_limit(e.news_id)?;
                }
                PendingFillAction::OpenLocal => {
                    // Local: фил по касанию цены фида; venue-фолбэк при отклонённой заявке
                    broker.enter(store, &e.coin, &e.side, e.limit, e.size, e.stop, e.tp, e.news_id).await?;
                    store.delete_pending_limit(e.news_id)?;
                    opened_today += 1;
                    info!(coin = %e.coin, side = %e.side, price = %e.limit, size = %e.size,
                          "лимитный вход исполнен");
                    let _ = store.log_event("info", "paper",
                        &format!("limit fill {} {} @ {:.2} size={:.6} stop={:.2} tp={:.2}",
                                 e.coin, e.side, e.limit, e.size, e.stop, e.tp));
                }
            }
            pending.remove(k);
        } else if now_ts() > e.expires {
            // TTL истёк: fallback по рынку, если дрейф жив (≤0.25R против нас);
            // те же риск-гейты, что при обычном fill (включая возраст сигнала)
            let r0 = (e.tp - e.limit).abs() / dec(p.rr.max(0.01));
            let halted = cfg.data_dir.join("HALT").exists();
            let open_now = store.get_open_positions()?;
            let on_coin = open_now.iter().filter(|x| x.coin == e.coin).count();
            let limits_ok = !halted && !venue_degraded && open_now.len() < mode.max_positions
                && on_coin < mode.max_per_coin
                && !broker.adl_blocked(store, &e.coin)?;
            let fallback_px = if p.entry_fallback_market && limits_ok && veto.is_none() {
                m.filter(|mark| fallback_ok(&e.side, e.limit, *mark, r0))
            } else { None };
            if let Some(m) = fallback_px {
                if broker.is_venue() { broker.cancel_limits(store, &e.coin).await?; }
                let entry = apply_slippage(m, e.side == "long", true, p.slippage_bps);
                let stop_dist = (e.limit - e.stop).abs();
                let (stop, tp) = if e.side == "long" {
                    (entry - stop_dist, entry + stop_dist * dec(p.rr))
                } else {
                    (entry + stop_dist, entry - stop_dist * dec(p.rr))
                };
                broker.enter(store, &e.coin, &e.side, entry, e.size, stop, tp, e.news_id).await?;
                store.delete_pending_limit(e.news_id)?;
                opened_today += 1;
                let action = if e.side == "long" { "open_long" } else { "open_short" };
                store.insert_intent(e.news_id, action,
                    &format!("лимит {:.2} не взят, дрейф жив — вход {} {} по рынку @ {entry:.2}",
                             e.limit, e.coin, e.side),
                    "approved: fallback_market")?;
                info!(coin = %e.coin, side = %e.side, price = %entry,
                      "лимит истёк → вход по рынку (fallback)");
                let _ = store.log_event("info", "paper",
                    &format!("fallback market {coin} {side} @ {entry:.2} (лимит {limit:.2} не взят)",
                             coin = e.coin, side = e.side, limit = e.limit));
            } else {
                let why = if !p.entry_fallback_market { "".to_string() }
                    else if !limits_ok { " (лимиты/HALT)".to_string() }
                    else if let Some(v) = veto { format!(" ({v})") }
                    else if m.is_none() { " (нет свежей цены HL >90с)".to_string() }
                    else { " (дрейф ушёл >0.25R — не гонимся)".to_string() };
                // TTL без fallback тоже обязан снять биржевую заявку:
                // удаление только из SQLite оставляло её жить без управления.
                if broker.is_venue() { broker.cancel_limits(store, &e.coin).await?; }
                store.insert_intent(e.news_id, "skip",
                    &format!("лимит {:.2} не исполнен за {}с — вход {} {} отменён{}",
                             e.limit, p.entry_ttl_secs, e.coin, e.side, why),
                    "expired: limit_ttl")?;
            }
            store.delete_pending_limit(e.news_id)?;
            pending.remove(k);
        } else {
            // venue: заявка должна лежать на бирже. Рестарт/отказ post-only —
            // ставим заново (cloid детерминирован, дубля не будет).
            if broker.is_venue() && !broker.limit_on_book(&e).await? {
                if let Err(err) = broker.place_limit(&e).await {
                    debug!(coin = %e.coin, error = %err, "maker limit re-place не удался");
                }
            }
            k += 1;
        }
    }

    for sig in store.unprocessed_signals(mode.min_conf, p.max_signal_age_secs)? {
        let action = if sig.direction == "long" { "open_long" } else { "open_short" };

        // дрейф-вход: первые entry_delay_secs после новости не торгуем
        // (зона HFT-реакции и худшего спреда). Без intent — сигнал подождёт.
        let age = now_ts() - sig.published_at;
        if age < p.entry_delay_secs { continue; }
        // протухший сигнал: разовый veto, чтобы журнал был чистым
        if age > p.max_signal_age_secs {
            store.insert_intent(sig.news_id, "skip",
                &format!("{} ({:.2}), но новости {} мин — дрейф отыгран",
                         sig.title, sig.confidence, age / 60),
                "vetoed: stale_signal")?;
            continue;
        }

        // Любой расход journal↔venue или сбой защиты/эквити — стоп новых
        // решений. Существующие позиции ведём, снапшот пишем, сигналы честно
        // помечаем veto, чтобы после ручного разбора они не выстрелили пачкой.
        if venue_degraded {
            store.insert_intent(sig.news_id, "skip",
                &format!("{} ({:.2}), но журнал/площадка требуют разбора или venue-защита недоступна",
                         sig.title, sig.confidence),
                "vetoed: venue_degraded")?;
            continue;
        }

        if daily_stop || dd30 {
            store.insert_intent(sig.news_id, "skip",
                &format!("{} ({:.2}), но сработал дневной стоп-предел {}% или стоп просадки 30% (эквити {:.2})",
                         sig.title, sig.confidence, p.daily_loss_limit_pct, current_eq),
                "vetoed: daily_loss")?;
            let _ = store.log_event("warn", "paper",
                &format!("daily_loss/dd30: новые входы запрещены, эквити {current_eq:.2}"));
            continue;
        }

        // venue-пол эквити (RUNBOOK-MAINNET §1): реальный счёт просел ниже $50
        // — новых входов нет (микро-остаток = шум сайзинга и комиссий), открытые
        // позиции продолжают вестись. Поднялся обратно — торговля сама оживёт.
        if broker.is_venue() && venue_eq.map(|q| q < dec(50.0)).unwrap_or(false) {
            store.insert_intent(sig.news_id, "skip",
                &format!("{} ({:.2}), но эквити {:.2} ниже $50 — новые входы остановлены (пол эквити)",
                         sig.title, sig.confidence, current_eq),
                "vetoed: equity_floor")?;
            continue;
        }

        // макро-окно ±5 мин (SPECS §5): high-impact макро только что вышло
        if macro_hot {
            store.insert_intent(sig.news_id, "skip",
                &format!("{} ({:.2}), но макро-окно ±5 мин от high-impact новости",
                         sig.title, sig.confidence),
                "vetoed: macro_window")?;
            continue;
        }

        // монета из assets; неподдерживаемые активы пропускаем с явной причиной
        let Some(coin) = pick_coin(&sig.assets, coins) else {
            store.insert_intent(sig.news_id, "skip",
                &format!("{} ({:.2}), активы {} вне списка", sig.title, sig.confidence, sig.assets),
                "vetoed: asset_not_allowed")?;
            continue;
        };
        // venue: монета в ADL-блоке (позиция исчезла мимо уровней) — вход
        // запрещён до ручного разбора (ADR-0008, тот же adl_suppressed, что exec)
        if broker.adl_blocked(store, coin)? {
            store.insert_intent(sig.news_id, "skip",
                &format!("{} ({:.2}), но {coin} в ADL-блоке — переоткрытие запрещено до ручного разбора",
                         sig.title, sig.confidence),
                "vetoed: adl_block")?;
            continue;
        }
        // свежесть рынка этой монеты: без тика за последние 90 сек торговля блокируется
        let (mark, tick_ts) = match store.latest_price_ts(coin)? {
            Some(x) => x,
            None => {
                store.insert_intent(sig.news_id, "skip",
                    &format!("{} — нет цены {coin}", sig.title), "vetoed: stale_market")?;
                continue;
            }
        };
        if now_ts() - tick_ts > MARKET_MAX_AGE {
            store.insert_intent(sig.news_id, "skip",
                &format!("{} — рынок {coin} завис (>90с без тика)", sig.title),
                "vetoed: stale_market")?;
            continue;
        }

        // журнал исходов: фиксируем цену t0 для ЛЮБОГО направленного сигнала,
        // даже если дальше будет veto — альфа измеряется независимо от сделок
        let ind_ctx = store.latest_indicator(coin).ok().flatten();
        store.insert_outcome(sig.news_id, coin, &sig.direction, sig.confidence,
                             dec_f64(mark), ind_ctx.as_ref())?;

        // ручной kill-switch (data/HALT из дашборда): новые входы запрещены,
        // открытые позиции продолжают вестись (стопы/трейлинг/тейки)
        if cfg.data_dir.join("HALT").exists() {
            store.insert_intent(sig.news_id, "skip",
                &format!("{} ({:.2}), но включён ручной HALT", sig.title, sig.confidence),
                "vetoed: manual_halt")?;
            continue;
        }

        // лимит сделок в сутки (анти-переторговка)
        let opened_today = store.positions_opened_since(now_ts() - 86400)?;
        if opened_today >= p.max_trades_per_day {
            store.insert_intent(sig.news_id, "skip",
                &format!("сигнал {} ({:.2}), но уже {} входов за 24ч (лимит {})",
                         sig.title, sig.confidence, opened_today, p.max_trades_per_day),
                "vetoed: max_trades_day")?;
            continue;
        }

        // лимиты: портфельный и на монету
        let open_now = store.get_open_positions()?;
        if open_now.len() >= mode.max_positions {
            store.insert_intent(sig.news_id, "skip",
                &format!("сигнал {} ({:.2}), но уже {} позиций (лимит {})",
                         sig.title, sig.confidence, open_now.len(), mode.max_positions),
                "vetoed: max_positions")?;
            continue;
        }
        let on_coin = open_now.iter().filter(|x| x.coin == coin).count();
        if on_coin >= mode.max_per_coin {
            store.insert_intent(sig.news_id, "skip",
                &format!("сигнал {} ({:.2}), но по {coin} уже {} позиций (лимит {})",
                         sig.title, sig.confidence, on_coin, mode.max_per_coin),
                "vetoed: max_per_coin")?;
            continue;
        }

        // индикаторы монеты: ATR-стоп + тренд/funding фильтры
        let ind = store.latest_indicator(coin)?.filter(|i| now_ts() - i.ts < INDICATOR_MAX_AGE);
        if let Some(i) = &ind {
            // тренд-фильтр (отключаемый в конфиге для бумажных экспериментов)
            if p.trend_filter {
                if let (Some(ef), Some(es)) = (i.ema_fast, i.ema_slow) {
                    if sig.direction == "long" && ef < es {
                        store.insert_intent(sig.news_id, "skip",
                            &format!("сигнал {} ({:.2}), но {coin} EMA50 < EMA200 (даунтренд)", sig.title, sig.confidence),
                            "vetoed: trend_down")?;
                        continue;
                    }
                    if sig.direction == "short" && ef > es {
                        store.insert_intent(sig.news_id, "skip",
                            &format!("сигнал {} ({:.2}), но {coin} EMA50 > EMA200 (аптренд)", sig.title, sig.confidence),
                            "vetoed: trend_up")?;
                        continue;
                    }
                }
            }
            if let Some(f) = i.funding {
                if sig.direction == "long" && f > p.funding_veto {
                    store.insert_intent(sig.news_id, "skip",
                        &format!("сигнал {} ({:.2}), но funding {coin} {:.4}%/ч — лонг дорог", sig.title, sig.confidence, f * 100.0),
                        "vetoed: funding_high")?;
                    continue;
                }
                if sig.direction == "short" && f < -p.funding_veto {
                    store.insert_intent(sig.news_id, "skip",
                        &format!("сигнал {} ({:.2}), но funding {coin} {:.4}%/ч — шорт дорог", sig.title, sig.confidence, f * 100.0),
                        "vetoed: funding_low")?;
                    continue;
                }
            }
        }

        let is_long = sig.direction == "long";

        // подтверждение техникой (SPECS §4): всплеск объёма 1ч ИЛИ сдвиг OI
        // за ~1ч. Без подтверждения confidence понижается на confirm_penalty;
        // если после этого ниже порога режима — veto. 0 = фильтр выключен.
        let mut eff_conf = sig.confidence;
        let mut confirm_note = String::new();
        if p.confirm_vol_spike > 0.0 {
            let vol_ok = matches!(ind.as_ref().and_then(|i| i.vol_spike),
                                  Some(s) if s >= p.confirm_vol_spike);
            let oi_ok = p.confirm_oi_chg > 0.0
                && matches!(ind.as_ref().and_then(|i| i.oi_chg),
                            Some(c) if c.abs() >= p.confirm_oi_chg);
            if vol_ok {
                confirm_note = format!("|vol×{:.1}",
                    ind.as_ref().and_then(|i| i.vol_spike).unwrap_or(0.0));
            } else if oi_ok {
                confirm_note = format!("|oi{:+.1}%",
                    ind.as_ref().and_then(|i| i.oi_chg).unwrap_or(0.0) * 100.0);
            } else {
                eff_conf -= p.confirm_penalty;
                confirm_note = format!("|без-подтв(−{:.2})", p.confirm_penalty);
            }
            if eff_conf < mode.min_conf {
                store.insert_intent(sig.news_id, "skip",
                    &format!("сигнал {} ({:.2}), но без подтверждения объёмом/OI (×{:.1} / {:.1}%): eff {:.2} < {:.2}",
                             sig.title, sig.confidence, p.confirm_vol_spike,
                             p.confirm_oi_chg * 100.0, eff_conf, mode.min_conf),
                    "vetoed: no_confirm")?;
                continue;
            }
        }

        // риск-сайзинг: риск = current_eq * risk_pct; size = risk / (stop distance).
        // База — эквити С нереализованным (current_eq), как у дневного стоп-предела:
        // при открытом минусе сайзинг не завышается.
        let risk_usd = current_eq * dec(mode.risk_pct) / Decimal::from(100);
        let atr = ind.as_ref().and_then(|i| i.atr).filter(|a| *a > 0.0);
        let funding = ind.as_ref().and_then(|i| i.funding);
        let (stop_dist, stop_kind) = match atr {
            Some(a) => (dec(a * p.atr_mult), format!("ATR×{:.1}", p.atr_mult)),
            None => (mark * dec(p.stop_pct) / Decimal::from(100),
                     format!("fix {:.1}%", p.stop_pct)),
        };
        let mut size = risk_usd / stop_dist;
        // суммарная экспозиция портфеля ≤ 2x current_eq
        let open_notional: Decimal = open_now.iter()
            .filter_map(|x| store.latest_price(&x.coin).ok().flatten()
                .map(|m| m * x.size_btc))
            .sum();
        let notional_left = current_eq * Decimal::from(2) - open_notional;
        if notional_left < dec(10.0) {
            store.insert_intent(sig.news_id, "skip",
                &format!("сигнал {} ({:.2}), но лимит экспозиции 2x исчерпан", sig.title, sig.confidence),
                "vetoed: exposure_cap")?;
            continue;
        }
        if size * mark > notional_left { size = notional_left / mark; }
        // F&G-модулятор (SPECS §4): толпа уже в такой позиции → размер режем
        let factor = fng_size_factor(is_long, fng, p.fng_extreme, p.fng_size_mult);
        let mut fng_note = String::new();
        if factor < 1.0 {
            size *= dec(factor);
            fng_note = format!("|fng{}×{:.2}", fng.unwrap_or(0), factor);
        }
        if size * mark < dec(10.0) {
            store.insert_intent(sig.news_id, "skip",
                &format!("сигнал {} ({:.2}), но сайз < $10", sig.title, sig.confidence),
                "vetoed: min_size")?;
            continue;
        }
        // вход: лимит у отката (maker-first, без проскальзывания) или рынок
        // по худшей цене (лонг дороже, шорт дешевле)
        let (entry, entry_kind) = if p.entry_limit {
            let l = if is_long { mark * (Decimal::ONE - dec(p.pullback_bps / 10000.0)) }
                    else { mark * (Decimal::ONE + dec(p.pullback_bps / 10000.0)) };
            (l, format!("limit{:.0}бпс", p.pullback_bps))
        } else {
            (apply_slippage(mark, is_long, true, p.slippage_bps), "market".to_string())
        };
        let (stop, tp) = if is_long {
            (entry - stop_dist, entry + stop_dist * dec(p.rr))
        } else {
            (entry + stop_dist, entry - stop_dist * dec(p.rr))
        };
        // комиссионный гейт (SPECS §5): ход до TP должен превышать полные
        // издержки круга в cost_gate_mult раз. Время удержания: при ATR-стопе
        // цена проходит ~1 ATR/час → atr_mult×rr ≈ 2.25ч; при фикс-% стопе —
        // консервативные 6ч (сигнал живёт до 2ч, внутридневной свинг).
        let move_pct = dec_f64((tp - entry).abs() / entry);
        let hold_hours = if atr.is_some() {
            (p.atr_mult * p.rr).clamp(1.0, 72.0)
        } else { 6.0 };
        let funding_abs = funding.map(f64::abs).unwrap_or(0.0);
        if !cost_gate_passes(move_pct, funding_abs, hold_hours,
                             p.slippage_bps, p.cost_gate_mult) {
            let round_trip = 2.0 * TAKER_FEE + 2.0 * p.slippage_bps / 10000.0
                + funding_abs * hold_hours;
            store.insert_intent(sig.news_id, "skip",
                &format!("сигнал {} ({:.2}), но ход до TP {:.2}% не бьёт порог {:.1}× издержек круга {:.3}% (funding {:.4}%/ч × {:.1}ч)",
                         sig.title, sig.confidence, move_pct * 100.0,
                         p.cost_gate_mult, round_trip * 100.0,
                         funding_abs * 100.0, hold_hours),
                "vetoed: cost_gate")?;
            continue;
        }
        let side = if is_long { "long" } else { "short" };
        let _intent_id = store.insert_intent(sig.news_id, action,
            &format!("{} (conf {:.2}) {coin} @ {:.2} [{}|{}{}{}]",
                     sig.title, sig.confidence, entry, stop_kind, mode_name,
                     confirm_note, fng_note),
            "approved")?;
        if p.entry_limit {
            // лимитный вход: позиция откроется по касанию цены (см. шаг 2.5);
            // venue — сразу ставим реальную пост-онли заявку на бирже
            let expires = now_ts() + p.entry_ttl_secs;
            store.save_pending_limit(sig.news_id, coin, side, entry, size,
                                     stop, tp, expires)?;
            let pe = PendingEntry {
                news_id: sig.news_id, coin: coin.to_string(), side: side.to_string(),
                limit: entry, size, stop, tp, expires,
            };
            if broker.is_venue() {
                match broker.place_limit(&pe).await {
                    Ok(()) => {
                        let _ = store.log_event("info", "paper",
                            &format!("maker limit on book {coin} {side} @ {entry:.2} size={size:.6}"));
                    }
                    Err(e) => {
                        // post-only отклонён (цена уже за лимитом): не страшно,
                        // фил по касанию фида догонит рыночным входом
                        let _ = store.log_event("info", "paper",
                            &format!("maker limit отклонён ({e:#}) — ждём касания по фиду, {coin} {side} @ {entry:.2}"));
                    }
                }
            }
            pending.push(pe);
            info!(coin, side, limit = %entry, size = %size, stop_kind, entry_kind, "лимитный вход выставлен");
            let _ = store.log_event("info", "paper",
                &format!("limit placed {coin} {side} @ {entry:.2} size={size:.6} ttl={}с [{entry_kind}]",
                         p.entry_ttl_secs));
        } else {
            broker.enter(store, coin, side, entry, size, stop, tp, sig.news_id).await?;
            info!(coin, side, price = %entry, size = %size, stop_kind, "позиция открыта");
            let _ = store.log_event("info", "paper",
                &format!("open {coin} {side} @ {entry:.2} size={size:.6} stop={stop:.2} tp={tp:.2} [{stop_kind}]"));
        }
    }

    // 4. Журнал исходов: замеры 1ч/4ч/24ч по ближайшему тику из истории
    let now = now_ts();
    for o in store.due_outcomes()? {
        for (horizon, secs, pending) in
            [("r1h", 3600i64, o.r1h.is_none()), ("r4h", 14400, o.r4h.is_none()),
             ("r24h", 86400, o.r24h.is_none())]
        {
            if !pending || o.t0 + secs > now { continue; }
            if let Some(px) = store.price_near(&o.coin, o.t0 + secs, 900)? {
                let raw = (px - o.price0) / o.price0 * 100.0;
                let signed = if o.direction == "short" { -raw } else { raw };
                store.set_outcome_return(o.news_id, horizon, signed)?;
            }
        }
    }
    Ok(())
}

/// Вето отложенного входа на момент исполнения: те же дневной стоп-предел,
/// лимит сделок/сутки и возраст сигнала, что у свежих входов. None по
/// возрасту (новость не найдена) — закрыто по умолчанию.
fn pending_veto(daily_stop: bool, opened_today: i64, max_trades: i64,
                age_secs: Option<i64>, max_age: i64, macro_hot: bool) -> Option<&'static str> {
    if daily_stop { return Some("дневной стоп-предел"); }
    if macro_hot { return Some("макро-окно ±5 мин"); }
    if opened_today >= max_trades { return Some("лимит сделок за 24ч"); }
    match age_secs {
        Some(a) if a > max_age => Some("сигнал протух"),
        None => Some("возраст сигнала неизвестен"),
        _ => None,
    }
}

#[derive(Debug, PartialEq)]
enum PendingFillAction {
    /// Фил уже на площадке: подтвердить журнал и стоп независимо от veto.
    ConfirmVenue,
    /// Фила нет, заявку надо снять по риск-вето.
    Cancel,
    /// Local-песочница может открыть позицию по касанию.
    OpenLocal,
}

/// Фактический maker-fill старше любого veto, обнаруженного тем же тиком:
/// veto может запретить будущую заявку, но не стирает уже исполненный ордер.
/// Иначе pending удалялся, а позиция оставалась без журнала и стопа (15.12).
fn pending_fill_action(has_venue_fill: bool, blocked: bool) -> PendingFillAction {
    if has_venue_fill { PendingFillAction::ConfirmVenue }
    else if blocked { PendingFillAction::Cancel }
    else { PendingFillAction::OpenLocal }
}

/// Venue-снапшот и денежные риск-гейты существуют только при фактическом
/// account_value. Журнальная оценка из старых sqlite-депозитов не является
/// заменой: иначе в кривую venue попадает фиктивный пик и ложный dd30.
fn should_write_equity_snapshot(is_venue: bool, venue_eq: Option<Decimal>) -> bool {
    !is_venue || venue_eq.is_some()
}

/// Стоп просадки 30% от пика эквити (SPECS §5).
fn drawdown_stop(peak: Decimal, current: Decimal) -> bool {
    peak > Decimal::ZERO && current <= peak * dec(0.7)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coins() -> Vec<String> {
        vec!["BTC".into(), "ETH".into(), "SOL".into()]
    }

    // --- pick_coin ---
    #[test]
    fn coin_from_assets() {
        assert_eq!(pick_coin(r#"["BTC"]"#, &coins()), Some("BTC"));
        assert_eq!(pick_coin(r#"["ETH","BTC"]"#, &coins()), Some("BTC"));
        assert_eq!(pick_coin(r#"["STRK"]"#, &coins()), None);
        assert_eq!(pick_coin("", &coins()), None);
        // строго по кавычкам: "BTCS" не должен матчить BTC
        assert_eq!(pick_coin(r#"["BTCS"]"#, &coins()), None);
    }

    // --- trailing_update: шорт ---
    // вход 50000, стоп 51500, TP 47750 → R0 = (50000-47750)/1.5 = 1500
    #[test]
    fn short_no_trail_before_1r() {
        // цена 49000: профит 1000 < R0=1500 → нет трейлинга
        assert!(trailing_update("short", dec(50000.0), dec(51500.0), dec(47750.0), None, dec(49000.0), 1.5, 1.0).is_none());
    }

    #[test]
    fn short_breakeven_at_1r() {
        // цена 48500: профит ровно 1500 = 1R → стоп = пик+R0 = 50000 (безубыток)
        let (peak, stop) = trailing_update("short", dec(50000.0), dec(51500.0), dec(47750.0), None, dec(48500.0), 1.5, 1.0).unwrap();
        assert_eq!(peak, dec(48500.0));
        assert!((stop - dec(50000.0)).abs() < dec(0.000001));
    }

    #[test]
    fn short_trails_down_and_never_loosens() {
        // новый пик 47000 → стоп = 48500
        let (_, stop) = trailing_update("short", dec(50000.0), dec(50000.0), dec(47750.0), Some(dec(48500.0)), dec(47000.0), 1.5, 1.0).unwrap();
        assert!((stop - dec(48500.0)).abs() < dec(0.000001));
        // отскок вверх: пик 47000, стоп уже 48500 → не отпускаем
        assert!(trailing_update("short", dec(50000.0), dec(48500.0), dec(47750.0), Some(dec(47000.0)), dec(47800.0), 1.5, 1.0).is_none());
    }

    // --- trailing_update: лонг ---
    // вход 50000, стоп 48500, TP 52250 → R0=1500
    #[test]
    fn long_trails_up() {
        // цена 51500 = +1R → стоп в безубыток 50000
        let (_, stop) = trailing_update("long", dec(50000.0), dec(48500.0), dec(52250.0), None, dec(51500.0), 1.5, 1.0).unwrap();
        assert!((stop - dec(50000.0)).abs() < dec(0.000001));
        // пик 53000 → стоп 51500; откат не ослабляет
        let (_, stop2) = trailing_update("long", dec(50000.0), dec(50000.0), dec(52250.0), Some(dec(51500.0)), dec(53000.0), 1.5, 1.0).unwrap();
        assert!((stop2 - dec(51500.0)).abs() < dec(0.000001));
        assert!(trailing_update("long", dec(50000.0), dec(51500.0), dec(52250.0), Some(dec(53000.0)), dec(52100.0), 1.5, 1.0).is_none());
    }

    // --- apply_slippage ---
    #[test]
    fn slippage_is_always_adverse() {
        // 2 бпс от 50000 = 10
        assert_eq!(apply_slippage(dec(50000.0), true, true, 2.0), dec(50010.0));   // вход лонг дороже
        assert_eq!(apply_slippage(dec(50000.0), false, true, 2.0), dec(49990.0));  // вход шорт дешевле
        assert_eq!(apply_slippage(dec(50000.0), true, false, 2.0), dec(49990.0));  // выход лонг дешевле
        assert_eq!(apply_slippage(dec(50000.0), false, false, 2.0), dec(50010.0)); // выход шорт дороже
    }

    // --- choose_mode: адаптивные режимы ---
    #[test]
    fn modes_adaptive() {
        let p = trader_core::PaperConfig::default();
        // в минусе к базе → defensive
        assert_eq!(choose_mode(990.0, 1000.0, 1013.0, 0, true, &p).name, "defensive");
        // просадка > 3% от пика → defensive даже в плюсе к базе
        assert_eq!(choose_mode(1000.0, 1000.0, 1040.0, 5, true, &p).name, "defensive");
        // +2% к базе, 2 победы подряд, у пика → aggressive
        assert_eq!(choose_mode(1021.0, 1000.0, 1021.0, 2, true, &p).name, "aggressive");
        // +2%, но серия всего 1 → normal
        assert_eq!(choose_mode(1021.0, 1000.0, 1021.0, 1, true, &p).name, "normal");
        // выключенная адаптивность → всегда normal
        assert_eq!(choose_mode(990.0, 1000.0, 1013.0, 0, false, &p).name, "normal");
        // aggressive риск выше, defensive — ниже и строже по сигналам
        let aggr = choose_mode(1021.0, 1000.0, 1021.0, 2, true, &p);
        let def = choose_mode(990.0, 1000.0, 1013.0, 0, true, &p);
        assert!(aggr.risk_pct > p.risk_pct && def.risk_pct < p.risk_pct);
        assert!(def.min_conf > p.min_confidence && aggr.min_conf < p.min_confidence);
    }

    // --- cost_gate_passes: комиссионный гейт (SPECS §5) ---
    #[test]
    fn cost_gate_blocks_unprofitable_moves() {
        // издержки круга: 2×0.00045 + 2×2бпс = 0.0013; funding 0; порог 3× = 0.0039
        // ход 0.3% < 0.39% → veto
        assert!(!cost_gate_passes(0.003, 0.0, 2.25, 2.0, 3.0));
        // ход 0.5% > 0.39% → проход
        assert!(cost_gate_passes(0.005, 0.0, 2.25, 2.0, 3.0));
        // funding 0.05%/ч на 2.25ч = 0.1125% сверху → порог 3×(0.13+0.1125)%=0.73%;
        // ход 0.5% уже не бьёт
        assert!(!cost_gate_passes(0.005, 0.0005, 2.25, 2.0, 3.0));
        // …а 0.8% бьёт
        assert!(cost_gate_passes(0.008, 0.0005, 2.25, 2.0, 3.0));
        // mult ≤ 0 — гейт выключен, любой ход проходит
        assert!(cost_gate_passes(0.00001, 0.0, 2.25, 2.0, 0.0));
        // типичный BTC-вход: ATR-стоп 1.5×, rr 1.5 → ход ~6.9%, порог 0.39% — проход
        assert!(cost_gate_passes(0.069, 0.0000125, 2.25, 2.0, 3.0));
    }

    // --- exit_price: тейк клампится к уровню, стоп — по рынку ---
    #[test]
    fn tp_exit_clamped_to_level() {
        // лонг: тик проскочил TP вверх — выход по уровню, не по mark
        assert_eq!(exit_price("long", dec(53000.0), dec(52250.0), true), dec(52250.0));
        // шорт: тик проскочил TP вниз — выход по уровню
        assert_eq!(exit_price("short", dec(47000.0), dec(47750.0), true), dec(47750.0));
        // стоп: гэп через уровень — честно по mark (хуже стопа)
        assert_eq!(exit_price("long", dec(48000.0), dec(52250.0), false), dec(48000.0));
        assert_eq!(exit_price("short", dec(52000.0), dec(47750.0), false), dec(52000.0));
    }

    // --- limit_filled / fng_size_factor: лимитные входы и F&G-модулятор ---
    #[test]
    fn limit_entry_fills_on_touch() {
        // лонг-лимит ниже рынка: ждём падения до цены
        assert!(!limit_filled("long", dec(49900.0), dec(50000.0)));
        assert!(limit_filled("long", dec(49900.0), dec(49900.0)));
        assert!(limit_filled("long", dec(49900.0), dec(49800.0)));
        // шорт-лимит выше рынка: ждём роста
        assert!(!limit_filled("short", dec(50100.0), dec(50000.0)));
        assert!(limit_filled("short", dec(50100.0), dec(50150.0)));
    }

    // --- fallback_ok: догон по рынку только пока дрейф жив (≤0.25R) ---
    #[test]
    fn fallback_only_within_quarter_r() {
        // шорт-лимит 50100 не взят, R0=1500: порог погони 375
        assert!(fallback_ok("short", dec(50100.0), dec(49900.0), dec(1500.0)));   // хуже на 200 ≤ 375
        assert!(fallback_ok("short", dec(50100.0), dec(49725.0), dec(1500.0)));   // ровно 0.25R
        assert!(!fallback_ok("short", dec(50100.0), dec(49000.0), dec(1500.0)));  // ушло на 1100 — погоня
        // лонг-лимит 49900 не взят: цена ушла вверх
        assert!(fallback_ok("long", dec(49900.0), dec(50100.0), dec(1500.0)));
        assert!(!fallback_ok("long", dec(49900.0), dec(51000.0), dec(1500.0)));
    }

    #[test]
    fn fng_modulator_cuts_crowded_side() {        // extreme fear (9) + шорт → режем; + лонг → полный размер
        assert_eq!(fng_size_factor(false, Some(9), 10, 0.5), 0.5);
        assert_eq!(fng_size_factor(true, Some(9), 10, 0.5), 1.0);
        // extreme greed (95) + лонг → режем; + шорт → полный
        assert_eq!(fng_size_factor(true, Some(95), 10, 0.5), 0.5);
        assert_eq!(fng_size_factor(false, Some(95), 10, 0.5), 1.0);
        // нейтральный F&G, нет данных, фильтр выключен → 1.0
        assert_eq!(fng_size_factor(false, Some(50), 10, 0.5), 1.0);
        assert_eq!(fng_size_factor(false, None, 10, 0.5), 1.0);
        assert_eq!(fng_size_factor(false, Some(5), 0, 0.5), 1.0);
    }

    // --- unrealized ---
    #[test]
    fn pnl_signs() {
        let long = PositionRow { id: 1, opened_at: 0, coin: "BTC".into(), side: "long".into(),
            entry_price: dec(50000.0), size_btc: dec(0.01), stop_price: dec(0.0),
            tp_price: dec(0.0), peak_price: None, funding_accrued: Decimal::ZERO };
        assert_eq!(unrealized(&long, dec(51000.0)), dec(10.0));
        let short = PositionRow { side: "short".into(), ..long };
        assert_eq!(unrealized(&short, dec(49000.0)), dec(10.0));
        assert_eq!(unrealized(&short, dec(51000.0)), dec(-10.0));
    }

    #[test]
    fn pending_veto_all_gates() {
        // ревью 07.12: fill/fallback лимитов обходили daily_loss/max_trades/stale
        assert_eq!(pending_veto(true, 0, 20, Some(60), 600, false), Some("дневной стоп-предел"));
        assert_eq!(pending_veto(false, 20, 20, Some(60), 600, false), Some("лимит сделок за 24ч"));
        assert_eq!(pending_veto(false, 0, 20, Some(3600), 600, false), Some("сигнал протух"));
        assert_eq!(pending_veto(false, 0, 20, Some(60), 600, true), Some("макро-окно ±5 мин"));
        assert!(pending_veto(false, 0, 20, None, 600, false).is_some()); // возраст неизвестен — закрыто
        assert!(pending_veto(false, 3, 20, Some(60), 600, false).is_none());
    }

    #[test]
    fn venue_fill_is_confirmed_even_after_veto() {
        // Регрессия 15.12: macro-window пришло после maker-фила; pending удалили,
        // а BTC 0.01012 остался на площадке без журнала и reduce-only стопа.
        assert_eq!(pending_fill_action(true, true), PendingFillAction::ConfirmVenue);
        assert_eq!(pending_fill_action(true, false), PendingFillAction::ConfirmVenue);
        assert_eq!(pending_fill_action(false, true), PendingFillAction::Cancel);
        assert_eq!(pending_fill_action(false, false), PendingFillAction::OpenLocal);
    }

    #[test]
    fn drawdown_30pct_from_peak() {
        // SPECS §5: −30% от пика = полный стоп новых входов
        assert!(drawdown_stop(dec(1000.0), dec(700.0)));
        assert!(drawdown_stop(dec(1000.0), dec(650.0)));
        assert!(!drawdown_stop(dec(1000.0), dec(701.0)));
        assert!(!drawdown_stop(Decimal::ZERO, Decimal::ZERO)); // нет истории — не стоп
    }

    #[test]
    fn venue_without_equity_skips_snapshot_and_risk_gates() {
        // Регрессия 15.12: timeout account_value записал журнальные $11 180
        // в кривую hl_testnet и включил ложный стоп просадки.
        assert!(!should_write_equity_snapshot(true, None));
        assert!(should_write_equity_snapshot(true, Some(dec(1000.0))));
        assert!(should_write_equity_snapshot(false, None));
    }

    #[test]
    fn stale_mark_price_is_not_tradeable() {
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        store.insert_price(now_ts() - MARKET_MAX_AGE - 1, "BTC", "50000").unwrap();
        assert_eq!(fresh_mark_price(&store, "BTC").unwrap(), None);
        store.insert_price(now_ts(), "BTC", "50100").unwrap();
        assert_eq!(fresh_mark_price(&store, "BTC").unwrap(), Some(dec(50100.0)));
        assert_eq!(fresh_mark_price(&store, "ETH").unwrap(), None);
    }

    #[tokio::test]
    async fn hung_tick_is_cut_by_deadline() {
        // Инцидент 09.12: user_state внутри SDK завис навсегда; supervisor не
        // мог помочь, потому что run не завершался. Таймер сокращён только в
        // тесте; боевой await_tick использует те же ветки с дедлайном 120с.
        let outcome = await_tick_with_deadline(async {
            std::future::pending::<()>().await;
            Ok(())
        }, Duration::from_millis(20)).await;
        assert!(matches!(outcome, TickOutcome::Timeout));
    }
}
