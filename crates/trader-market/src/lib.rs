//! trader-market: котировки Hyperliquid → SQLite.
//! Primary: WebSocket allMids (реальное время, точность стопов).
//! Fallback: REST-поллинг при обрыве WS (backoff + автовозврат).

use anyhow::{Context, Result};
use futures_util::{FutureExt, SinkExt, StreamExt};
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::connect_async;
use trader_core::{Config, now_ts};
use trader_store::Store;
use tracing::{info, warn};

/// Endpoints зависят от площадки (market.testnet): цены, свечи, funding и
/// openInterest должны быть с той площадки, куда зеркало исполняет ордера.
/// Инцидент 07.12: фид шёл с мейннета при торговле на тестнете (премия
/// тестнета ~1.5–2%), paper не видел реальных цен исполнения.
fn ws_url(testnet: bool) -> &'static str {
    if testnet { "wss://api.hyperliquid-testnet.xyz/ws" } else { "wss://api.hyperliquid.xyz/ws" }
}
fn info_url(testnet: bool) -> &'static str {
    if testnet { "https://api.hyperliquid-testnet.xyz/info" } else { "https://api.hyperliquid.xyz/info" }
}

type SharedAssetCtx = Arc<std::sync::Mutex<std::collections::HashMap<String, (f64, f64, i64)>>>;

/// Удалённый разрыв рабочей сессии — штатный повод быстро получить свежий
/// snapshot заново. Растущий backoff нужен только при неудачном handshake.
fn next_reconnect_delay(established: bool, backoff: &mut u64) -> u64 {
    if established {
        *backoff = 5;
        return 1;
    }
    let delay = *backoff;
    *backoff = (*backoff * 2).min(120);
    delay
}

/// До трёх REST-попыток в фоне: reconnect при этом не блокируется. Atomic
/// запрещает наложение retry-задач при повторных сбоях WS.
fn spawn_rest_retry(store: &Arc<Store>, coins: &[String], info: &str,
                    allow_bybit: bool, running: Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::atomic::Ordering;
    if running.swap(true, Ordering::AcqRel) { return; }
    let store = Arc::clone(store);
    let coins = coins.to_vec();
    let info = info.to_string();
    tokio::spawn(async move {
        let mut last_error = None;
        for attempt in 0..3 {
            match rest_once(&store, &coins, &info, allow_bybit).await {
                Ok(n) if n > 0 => { running.store(false, Ordering::Release); return; }
                Ok(_) => last_error = Some("ноль котировок".to_string()),
                Err(e) => last_error = Some(format!("{e:#}")),
            }
            if attempt < 2 { tokio::time::sleep(Duration::from_secs(2)).await; }
        }
        let _ = store.log_event("warn", "market", &format!(
            "котировки REST не восстановлены после 3 попыток: {}",
            last_error.unwrap_or_else(|| "неизвестная ошибка".into())));
        running.store(false, Ordering::Release);
    });
}

pub async fn run(cfg: Config, store: Arc<Store>) {
    let coins = cfg.market.coins.clone();
    let testnet = cfg.market.testnet;
    let mut backoff = 5u64;
    let shared_ctx: SharedAssetCtx = Arc::new(std::sync::Mutex::new(Default::default()));
    let rest_retry_running = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ws_established = Arc::new(std::sync::atomic::AtomicBool::new(false));

    // индикаторы (ATR/EMA/funding) — отдельный цикл, не зависит от WS.
    // Свой мини-супервизор: паника detached-таска иначе молча убила бы
    // индикаторы навсегда (внешний супервизор traderd его не видит).
    {
        let cfg_i = cfg.clone();
        let store_i = Arc::clone(&store);
        let ctx_i = Arc::clone(&shared_ctx);
        tokio::spawn(async move {
            loop {
                let c = cfg_i.clone();
                let st = Arc::clone(&store_i);
                let ctx = Arc::clone(&ctx_i);
                let res = std::panic::AssertUnwindSafe(indicators_loop(c, st, ctx))
                    .catch_unwind().await;
                let why = if res.is_err() { "паника" } else { "завершился" };
                warn!(why, "indicators_loop упал — перезапуск через 60с");
                let _ = store_i.log_event("error", "market",
                    &format!("indicators_loop {why} — перезапуск через 60с"));
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }

    loop {
        use std::sync::atomic::Ordering;
        ws_established.store(false, Ordering::Release);
        let result = ws_loop(&store, &coins, ws_url(testnet), &shared_ctx,
                             &ws_established).await;
        let established = ws_established.load(Ordering::Acquire);
        match result {
            Ok(_) => warn!("ws поток завершился, переподключение"),
            Err(e) => {
                warn!(error = %e, established, "ws упал, fallback на REST");
                let _ = store.log_event("warn", "market", &format!("ws down: {e:#}"));
            }
        }
        // REST — только той же площадки; Bybit разрешён лишь для mainnet.
        spawn_rest_retry(&store, &coins, info_url(testnet), bybit_fallback_allowed(testnet),
                         Arc::clone(&rest_retry_running));
        tokio::time::sleep(Duration::from_secs(next_reconnect_delay(established, &mut backoff))).await;
    }
}

async fn ws_loop(store: &Arc<Store>, coins: &[String], url: &str,
                 shared_ctx: &SharedAssetCtx,
                 established: &Arc<std::sync::atomic::AtomicBool>) -> Result<()> {
    // таймаут и на handshake тоже: зависший connect без него молчал бы вечно
    let (mut ws, _) = tokio::time::timeout(Duration::from_secs(20), connect_async(url))
        .await.context("ws connect timeout 20с")?.context("ws connect")?;
    // BBO для цены + activeAssetCtx для funding/OI. Второй канал заменяет
    // тяжёлый metaAndAssetCtxs (~63 КБ на каждую монету каждые 5 минут).
    for coin in coins {
        for kind in ["bbo", "activeAssetCtx"] {
            let sub = serde_json::json!({
                "method": "subscribe",
                "subscription": {"type": kind, "coin": coin}
            });
            ws.send(tokio_tungstenite::tungstenite::Message::Text(sub.to_string().into()))
                .await?;
        }
    }
    info!(coins = coins.len(), "ws: подписки bbo + activeAssetCtx активны");
    established.store(true, std::sync::atomic::Ordering::Release);
    let _ = store.log_event("info", "market", "ws connected (bbo + activeAssetCtx)");

    // Watchdog: тишина >60с = полуоткрытый TCP-труп (05.12.2026: 73 минуты
    // без тиков). На тонком testnet BBO может молчать и на живом соединении,
    // поэтому каждые 30с шлём прикладной ping; watchdog меряет ЛЮБОЙ ответ,
    // а не только смену котировки. Если деградировавший testnet не отвечает,
    // рабочая сессия переподключается через 1с без накопления backoff.
    let mut ping = tokio::time::interval(Duration::from_secs(30));
    ping.tick().await; // первый немедленный тик interval не считается периодом
    let mut last_message = tokio::time::Instant::now();
    loop {
        let watchdog = tokio::time::sleep_until(last_message + Duration::from_secs(60));
        tokio::pin!(watchdog);
        tokio::select! {
            _ = &mut watchdog => anyhow::bail!("ws: 60с без сообщений (watchdog)"),
            _ = ping.tick() => {
                ws.send(tokio_tungstenite::tungstenite::Message::Text(
                    serde_json::json!({"method": "ping"}).to_string().into())).await?;
            }
            msg = ws.next() => {
                last_message = tokio::time::Instant::now();
                let msg = match msg {
                    None => anyhow::bail!("ws: поток закрыт"),
                    Some(m) => m?,
                };
                let text = match msg {
                    tokio_tungstenite::tungstenite::Message::Text(t) => t,
                    tokio_tungstenite::tungstenite::Message::Ping(p) => {
                        ws.send(tokio_tungstenite::tungstenite::Message::Pong(p)).await?;
                        continue;
                    }
                    _ => continue,
                };
                let v: serde_json::Value = match serde_json::from_str(&text) { Ok(v) => v, Err(_) => continue };
                if v["channel"] == "activeAssetCtx" {
                    if let Some((coin, funding, oi)) = parse_asset_ctx(&v["data"]) {
                        shared_ctx.lock().unwrap().insert(coin, (funding, oi, now_ts()));
                    }
                    continue;
                }
                if v["channel"] != "bbo" { continue; }
                let data = &v["data"];
                let Some(coin) = data["coin"].as_str() else { continue };
                if !coins.iter().any(|c| c == coin) { continue; }
                let Some(bb) = data["bbo"].as_array() else { continue; };
                if bb.len() != 2 { continue; }
                let (Some(bid), Some(ask)) = (bb[0]["px"].as_str(), bb[1]["px"].as_str()) else { continue; };
                let (Ok(b), Ok(a)) = (bid.parse::<f64>(), ask.parse::<f64>()) else { continue };
                if b <= 0.0 || a <= 0.0 { continue; }
                let mid = (a + b) / 2.0;
                // Полная точность тика: для дешёвых активов округление до 4 знаков
                // давало >0.01% ошибки. Decimal-печать без кастомного формата.
                store.insert_price(now_ts(), coin, &trader_core::dec(mid).to_string())?;
            }
        }
    }
}

/// activeAssetCtx: coin, funding, openInterest. Битые/неполные данные
/// пропускаем — ноль здесь был бы валидным, но ложным значением.
fn parse_asset_ctx(data: &serde_json::Value) -> Option<(String, f64, f64)> {
    let coin = data["coin"].as_str()?.to_string();
    let funding = data["ctx"]["funding"].as_str()?.parse().ok()?;
    let oi = data["ctx"]["openInterest"].as_str()?.parse().ok()?;
    Some((coin, funding, oi))
}

/// Резервный Bybit допустим только для mainnet. Testnet HL торгуется со
/// своей премией: чужая цена меняет стопы, лимиты и решения риск-движка.
fn bybit_fallback_allowed(testnet: bool) -> bool { !testnet }

/// REST-цепочка: HL allMids → (только mainnet) Bybit tickers.
async fn rest_once(store: &Store, coins: &[String], info: &str,
                   allow_bybit: bool) -> Result<usize> {
    let hl = rest_hl(store, coins, info).await;
    if matches!(&hl, Ok(n) if *n > 0) { return hl; }
    if !allow_bybit {
        let msg = match hl {
            Ok(_) => "HL REST вернул ноль котировок".to_string(),
            Err(e) => format!("{e:#}"),
        };
        // В события пишет только spawn_rest_retry после последней попытки:
        // три временных таймаута подряд не должны утраивать алерты.
        warn!("HL REST недоступен; cross-venue fallback запрещён");
        anyhow::bail!(msg);
    }
    warn!("HL REST недоступен → Bybit");
    let n = rest_bybit(store, coins).await?;
    let _ = store.log_event("warn", "market", "котировки: fallback на Bybit");
    Ok(n)
}

async fn rest_hl(store: &Store, coins: &[String], info: &str) -> Result<usize> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    let resp: serde_json::Value = client.post(info)
        .json(&serde_json::json!({"type": "allMids"}))
        .send().await?.error_for_status()?.json().await?;
    let ts = now_ts();
    let mut n = 0;
    for coin in coins {
        if let Some(p) = resp.get(coin).and_then(|v| v.as_str()) {
            store.insert_price(ts, coin, p)?;
            n += 1;
        }
    }
    info!(coins = n, "rest fallback: котировки обновлены (HL)");
    Ok(n)
}

/// Bybit v5 tickers (linear perps). Проверено 05.12.2026: доступен из нашей
/// сети, где Binance/Coinbase молчат. Цена — lastPrice по {COIN}USDT.
async fn rest_bybit(store: &Store, coins: &[String]) -> Result<usize> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;
    let ts = now_ts();
    let mut n = 0;
    for coin in coins {
        let resp: serde_json::Value = client
            .get(format!("https://api.bybit.com/v5/market/tickers?category=linear&symbol={coin}USDT"))
            .send().await?.error_for_status()?.json().await?;
        if let Some(p) = resp["result"]["list"][0]["lastPrice"].as_str() {
            store.insert_price(ts, coin, p)?;
            n += 1;
        }
    }
    info!(coins = n, "rest fallback: котировки обновлены (Bybit)");
    Ok(n)
}

// ---------- индикаторы: ATR(14), EMA(50/200) на 1h-свечах + funding ----------

/// Периодический пересчёт индикаторов. Свечи HL (26 инкрементально, 300 на
/// холодном старте), funding/OI из потокового activeAssetCtx. Снапшот — SQLite.
async fn indicators_loop(cfg: Config, store: Arc<Store>, shared_ctx: SharedAssetCtx) {
    // старт с задержкой: пусть сначала поднимется WS
    tokio::time::sleep(Duration::from_secs(15)).await;
    let client = match reqwest::Client::builder().timeout(Duration::from_secs(30)).build() {
        Ok(c) => c,
        Err(e) => { warn!(error = %e, "http client для индикаторов не создался"); return; }
    };
    // свечи/funding — с той же площадки, что и котировки: paper считает
    // стопы/TP по этим ценам, зеркало исполняет там же.
    let info = info_url(cfg.market.testnet);
    loop {
        for coin in &cfg.market.coins {
            if let Err(e) = refresh_indicator(&client, &store, coin, info, &shared_ctx).await {
                warn!(error = %e, coin, "индикатор не посчитался");
                let _ = store.log_event("warn", "market",
                    &format!("indicators {coin}: {e:#}"));
            }
        }
        // часовые свечи не требуют частого опроса; 5 минут достаточно.
        // Кросс-чек — только для мейннета: тестнет системно торгуется с
        // премией к Bybit, постоянное расхождение >1% залило бы журнал.
        if !cfg.market.testnet {
            cross_check_btc(&client, &store).await;
        }
        // retention тиков: храним 7 суток (исходам сигналов хватает 24ч+),
        // иначе market_prices растёт ~250k строк/сутки бесконечно
        match store.prune_prices(now_ts() - 7 * 86400) {
            Ok(n) if n > 0 => info!(removed = n, "retention: старые тики удалены"),
            _ => {}
        }
        // retention остального: события 14сут, эквити 30сут, свечи 90сут
        let _ = store.prune_history();
        tokio::time::sleep(Duration::from_secs(300)).await;
    }
}

/// Кросс-чек цен: HL vs Bybit. Расхождение > 1% = аномалия площадки/канала,
/// событие в журнал (не торговое действие, но смотрящий увидит).
async fn cross_check_btc(client: &reqwest::Client, store: &Arc<Store>) {
    let Ok(hl) = store.latest_price("BTC") else { return };
    let Some(hl) = hl.map(trader_core::dec_f64) else { return };
    let bybit = async {
        let resp: serde_json::Value = client
            .get("https://api.bybit.com/v5/market/tickers?category=linear&symbol=BTCUSDT")
            .send().await?.error_for_status()?.json().await?;
        resp["result"]["list"][0]["lastPrice"].as_str()
            .and_then(|s| s.parse::<f64>().ok())
            .context("bybit price")
    }.await;
    match bybit {
        Ok(bb) if bb > 0.0 => {
            let div = (hl - bb).abs() / bb;
            if div > 0.01 {
                let _ = store.log_event("error", "market",
                    &format!("РАСХОЖДЕНИЕ цен: HL {hl:.0} vs Bybit {bb:.0} ({:.2}%)", div * 100.0));
                warn!(hl, bybit = bb, "расхождение котировок > 1%");
            }
        }
        _ => {} // Bybit недоступен — не шумим, это фолбэк-контроль
    }
}

type Candle = (i64, f64, f64, f64, f64, f64); // ts, o, h, l, c, volume

/// Дедуп по времени: свежие OHLCV заменяют кэш, объём старой записи не
/// выдумываем (у неё 0). Сортировка по ts нужна ATR/EMA.
fn merge_candles(cached: &[(i64, f64, f64, f64, f64)], fresh: Vec<Candle>) -> Vec<Candle> {
    let mut by_ts = std::collections::BTreeMap::new();
    for (ts, o, h, l, c) in cached {
        by_ts.insert(*ts, (*ts, *o, *h, *l, *c, 0.0));
    }
    for row in fresh { by_ts.insert(row.0, row); }
    by_ts.into_values().collect()
}

async fn refresh_indicator(client: &reqwest::Client, store: &Store, coin: &str,
                           info: &str, shared_ctx: &SharedAssetCtx) -> Result<()> {
    // Холодный старт требует 300 свечей. Дальше EMA/ATR считаются по SQLite,
    // а по сети идут только 26 свечей для обновления OHLC и volume-spike.
    // Инцидент 09.12: полный пакет каждые 5 минут стабильно ловил таймаут.
    let cached = store.candles_recent(coin, 300)?;
    let hours = if cached.len() < 205 { 300 } else { 26 };
    let now_ms = now_ts() * 1000;
    let start_ms = now_ms - hours * 3600 * 1000;
    let req = serde_json::json!({
        "type": "candleSnapshot",
        "req": {"coin": coin, "interval": "1h",
                "startTime": start_ms, "endTime": now_ms}
    });
    let candles: serde_json::Value = client.post(info).json(&req)
        .send().await.context("candleSnapshot send")?
        .error_for_status().context("candleSnapshot http")?
        .json().await.context("candleSnapshot json")?;
    let arr = candles.as_array().context("candleSnapshot не массив")?;
    let mut fresh = Vec::with_capacity(arr.len());
    for c in arr {
        let f = |k: &str| c[k].as_str().and_then(|s| s.parse::<f64>().ok());
        if let (Some(t), Some(o), Some(h), Some(l), Some(cl)) =
            (c["t"].as_i64(), f("o"), f("h"), f("l"), f("c")) {
            let ts = t / 1000;
            let volume = f("v").unwrap_or(0.0);
            store.upsert_candle(coin, ts, o, h, l, cl)?;
            fresh.push((ts, o, h, l, cl, volume));
        }
    }
    let series = merge_candles(&cached, fresh);
    let n = series.len();
    anyhow::ensure!(n >= 205, "мало свечей для индикаторов: {n}");
    let highs: Vec<f64> = series.iter().map(|c| c.2).collect();
    let lows: Vec<f64> = series.iter().map(|c| c.3).collect();
    let closes: Vec<f64> = series.iter().map(|c| c.4).collect();
    let volumes: Vec<f64> = series.iter().map(|c| c.5).collect();

    // ATR(14): SMA от True Range
    let mut trs = Vec::with_capacity(n);
    for i in 1..n {
        let tr = (highs[i] - lows[i])
            .max((highs[i] - closes[i - 1]).abs())
            .max((lows[i] - closes[i - 1]).abs());
        trs.push(tr);
    }
    let atr = trs[trs.len() - 14..].iter().sum::<f64>() / 14.0;

    // EMA(50) и EMA(200) по закрытиям
    let ema_fast = ema(&closes, 50);
    let ema_slow = ema(&closes, 200);

    // Потоковый activeAssetCtx заменяет metaAndAssetCtxs (~63 КБ, >90с).
    // Если потока ещё не было — None, а не молчаливый ноль.
    let (funding, oi) = shared_ctx.lock().unwrap().get(coin)
        .map(|(f, o, _)| (Some(*f), Some(*o))).unwrap_or((None, None));

    let spike = vol_spike(&volumes);

    // OI-подтверждение (SPECS §4): изменение открытого интереса к референсу
    // ~часовой давности. Референс ротируется раз в час; между ротациями
    // держим последнее вычисленное значение (свежесть ограничена часом).
    let now = now_ts();
    let old = store.latest_indicator(coin).ok().flatten();
    let (mut oi_ref, mut oi_ref_ts) = old.as_ref()
        .map(|o| (o.oi_ref, o.oi_ref_ts)).unwrap_or((None, None));
    let mut oi_chg = old.as_ref().and_then(|o| o.oi_chg);
    match (oi, oi_ref, oi_ref_ts) {
        (Some(cur), Some(r), Some(t)) if t <= now - 3600 && r > 0.0 => {
            oi_chg = Some((cur - r) / r);
            oi_ref = Some(cur);
            oi_ref_ts = Some(now);
        }
        (Some(cur), None, _) => { oi_ref = Some(cur); oi_ref_ts = Some(now); }
        _ => {}
    }

    store.upsert_indicator(coin, atr, ema_fast, ema_slow, funding, spike, oi,
                           oi_ref, oi_ref_ts, oi_chg)?;
    info!(coin, atr = format!("{atr:.0}"), ema50 = format!("{ema_fast:.0}"),
          ema200 = format!("{ema_slow:.0}"), funding = ?funding,
          vol_spike = ?spike, "индикаторы обновлены");
    Ok(())
}

/// Всплеск объёма: последняя ЗАКРЫТАЯ часовая свеча к медиане 24 предыдущих
/// (последняя свеча массива — формирующаяся, в расчёт не берём).
/// None — данных мало или медиана нулевая.
fn vol_spike(volumes: &[f64]) -> Option<f64> {
    if volumes.len() < 26 { return None; }
    let closed = &volumes[..volumes.len() - 1];
    let last = *closed.last()?;
    let mut hist: Vec<f64> = closed[closed.len() - 25..closed.len() - 1].to_vec();
    hist.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = (hist[11] + hist[12]) / 2.0;
    if median <= 0.0 { return None; }
    Some(last / median)
}

/// Классическая EMA по всей серии; последнее значение.
fn ema(values: &[f64], period: usize) -> f64 {
    let k = 2.0 / (period as f64 + 1.0);
    let mut e = values[0];
    for v in &values[1..] {
        e = v * k + e * (1.0 - k);
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vol_spike_detection() {
        // 26 свечей: 25 по 100, последняя закрытая 300, формирующаяся — любая
        let mut v = vec![100.0; 25];
        v.push(300.0); // последняя закрытая
        v.push(50.0);  // формирующаяся — игнорируется
        let s = vol_spike(&v).unwrap();
        assert!((s - 3.0).abs() < 1e-9);
        // без всплеска ≈ 1
        let flat = vec![100.0; 27];
        assert!((vol_spike(&flat).unwrap() - 1.0).abs() < 1e-9);
        // мало данных → None
        assert!(vol_spike(&[100.0; 10]).is_none());
        // нулевая медиана → None (не делим на ноль)
        assert!(vol_spike(&[0.0; 27]).is_none());
    }

    #[test]
    fn ema_converges() {
        // константный ряд → EMA равна константе
        assert!((ema(&[5.0; 300], 50) - 5.0).abs() < 1e-9);
    }

    #[test]
    fn incremental_candles_preserve_history_and_fresh_volume() {
        let cached = vec![(1, 10.0, 12.0, 9.0, 11.0),
                          (2, 11.0, 13.0, 10.0, 12.0)];
        let fresh = vec![(2, 11.0, 14.0, 10.5, 13.0, 250.0),
                         (3, 13.0, 15.0, 12.0, 14.0, 300.0)];
        let merged = merge_candles(&cached, fresh);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].0, 1);
        assert_eq!(merged[0].5, 0.0, "старый объём не выдумываем");
        assert_eq!(merged[1].2, 14.0, "свежий OHLC заменяет кэш");
        assert_eq!(merged[1].5, 250.0);
        assert_eq!(merged[2].0, 3);
    }

    #[test]
    fn active_asset_ctx_parses_funding_and_oi() {
        let data = serde_json::json!({"coin": "BTC", "ctx": {
            "funding": "0.0000125", "openInterest": "60.04228"
        }});
        let (coin, funding, oi) = parse_asset_ctx(&data).unwrap();
        assert_eq!(coin, "BTC");
        assert!((funding - 0.0000125).abs() < 1e-12);
        assert!((oi - 60.04228).abs() < 1e-9);
        assert!(parse_asset_ctx(&serde_json::json!({"coin": "BTC", "ctx": {}})).is_none());
    }

    #[test]
    fn testnet_never_uses_cross_venue_prices() {
        // Инцидент 09.12: при нестабильном HL testnet стопы и входы снова
        // считались по Bybit. Резерв допустим только на mainnet.
        assert!(!bybit_fallback_allowed(true));
        assert!(bybit_fallback_allowed(false));
    }

    #[test]
    fn remote_ws_disconnects_never_grow_reconnect_backoff() {
        // 14.12: публичный testnet рвал установленные сессии каждые 49–50с.
        // Старый backoff доходил до 120с и сам создавал дополнительный простой.
        let mut backoff = 5;
        for _ in 0..20 {
            assert_eq!(next_reconnect_delay(true, &mut backoff), 1);
        }
        // Ошибки handshake — обратная ситуация: ограниченный рост до 120с.
        for expected in [5, 10, 20, 40, 80, 120, 120] {
            assert_eq!(next_reconnect_delay(false, &mut backoff), expected);
        }
        // Любая установленная сессия возвращает connect-backoff к началу.
        assert_eq!(next_reconnect_delay(true, &mut backoff), 1);
        assert_eq!(next_reconnect_delay(false, &mut backoff), 5);
    }
}
