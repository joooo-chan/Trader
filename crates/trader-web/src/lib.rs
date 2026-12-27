//! trader-web: read-only дашборд этапа 0. Только localhost (SPECS §6).

use anyhow::Result;
use axum::{extract::{Query, State}, response::{Html, IntoResponse}, routing::get, Json, Router};
use serde::Serialize;
use std::sync::Arc;
use trader_store::Store;
use tracing::info;

const REAL: &str = include_str!("../static/real.html");

#[derive(Clone)]
struct AppState {
    store: Arc<Store>,
    /// конфиг LLM: url, модель, промпты, скрипт запуска
    llm: trader_core::LlmConfig,
    /// интервал опроса по источнику — для честного «жив/мёртв»
    source_intervals: std::collections::HashMap<String, u64>,
    /// путь к файлу kill-switch'а (data/HALT)
    halt_path: std::path::PathBuf,
    start_equity: f64,
    /// разрешённые монеты (market.coins) — валидация query-параметров
    coins: Vec<String>,
    /// кэш свечей по (монета,таймфрейм)
    candle_cache: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, (i64, serde_json::Value)>>>,
    /// кэш AI-брифа: (ts, текст), TTL 1 час
    brief_cache: std::sync::Arc<std::sync::Mutex<Option<(i64, String)>>>,
    /// мгновенное пробуждение paper-движка при ручных действиях
    /// (смена режима, HALT) — иначе применение ждало бы тика 20с
    wake_paper: std::sync::Arc<tokio::sync::Notify>,
    /// адрес реального аккаунта HL (выведен из secrets.toml при старте);
    /// None — ключа нет, страница /real честно скажет «не настроено»
    real_address: Option<String>,
    /// кэш /api/real (TS, ответ): HL info не ддосим, TTL 15с
    real_cache: std::sync::Arc<std::sync::Mutex<Option<(i64, serde_json::Value)>>>,
    /// unified-аккаунт HL — свойство аккаунта, не меняется со временем.
    /// Запоминаем: иначе кратковременный разъезд perps/spot в момент сделок
    /// давал «не unified» → сумма → всплески кривой (07.12).
    unified_venues: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    /// exec включён и на какой сети — для строки в общем мониторинге
    exec_info: (bool, bool),
}

#[derive(Serialize)]
struct StatusResponse {
    mode: &'static str,
    version: &'static str,
    news_total: i64,
    sources: Vec<trader_store::SourceStat>,
    fear_greed: Option<trader_store::FngRow>,
    sentiment: Option<trader_store::SentimentStats>,
    llm_online: bool,
    sentiment_queue: i64,
    halted: bool,
    intervals: std::collections::HashMap<String, u64>,
    now: i64,
}

pub async fn serve(store: Arc<Store>, addr: &str, llm: trader_core::LlmConfig,
                   source_intervals: std::collections::HashMap<String, u64>,
                   halt_path: std::path::PathBuf, start_equity: f64,
                   coins: Vec<String>, wake_paper: std::sync::Arc<tokio::sync::Notify>,
                   real_address: Option<String>, exec_info: (bool, bool)) -> Result<()> {
    let state = AppState { store, llm, source_intervals, halt_path, start_equity, coins,
        candle_cache: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        brief_cache: std::sync::Arc::new(std::sync::Mutex::new(None)),
        wake_paper, real_address,
        real_cache: std::sync::Arc::new(std::sync::Mutex::new(None)), exec_info,
        // Наши аккаунты HL — unified (07.12, подтверждено UI биржи). Тип
        // аккаунта постоянен → сидим оба: иначе первый фетч на разъезде
        // perps/spot мог дать сумму (двойной счёт) до первого совпадения.
        // Если заведём другой (не unified) аккаунт — убрать из сида.
        unified_venues: std::sync::Arc::new(std::sync::Mutex::new(
            ["mainnet".to_string(), "testnet".to_string()].into_iter().collect())) };
    let app = Router::new()
        // Рабочий режим владельца — прямое исполнение на testnet HL.
        // /real остаётся отдельной страницей mainnet для будущего перехода.
        .route("/", get(|| async { axum::response::Redirect::permanent("/testnet") }))
        // Старая sqlite-песочница в пользовательский режим не входит.
        .route("/paper", get(|| async { axum::response::Redirect::permanent("/testnet") }))
        .route("/real", get(real_page))
        .route("/testnet", get(testnet_page))
        .route("/api/real", get(real_api))
        .route("/api/status", get(status))
        .route("/api/news", get(news))
        .route("/api/trading", get(trading))
        .route("/api/llm/toggle", axum::routing::post(llm_toggle))
        .route("/api/halt/toggle", axum::routing::post(halt_toggle))
        .route("/api/mode/set", axum::routing::post(mode_set))
        .route("/api/adl/clear", axum::routing::post(adl_clear))
        .route("/api/health", get(health))
        .route("/api/events", get(events_api))
        .route("/api/candles", get(candles_api))
        .route("/api/price", get(price_api))
        .route("/api/brief", get(brief))
        .route("/api/paper/deposit", axum::routing::post(paper_deposit))
        .route("/static/lwc.js", get(lwc_js))
        .route("/static/three.js", get(three_js))
        .route("/static/stonks.png", get(fav_up))
        .route("/static/notstonks.png", get(fav_down))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!(addr, "дашборд поднят");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn status(State(s): State<AppState>) -> Json<StatusResponse> {
    let news_total = s.store.news_count().unwrap_or(0);
    let sources = s.store.source_stats().unwrap_or_default().into_iter()
        .filter(|x| s.source_intervals.contains_key(&x.source)).collect();
    let fear_greed = s.store.latest_fng().ok().flatten();
    let sentiment = s.store.sentiment_stats().ok();
    let llm_online = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2)).build() {
        Ok(c) => matches!(c.get(format!("{}/health", s.llm.url)).send().await, Ok(r) if r.status().is_success()),
        Err(_) => false,
    };
    Json(StatusResponse {
        mode: if s.exec_info.0 {
            if s.exec_info.1 { "venue-testnet" } else { "venue-mainnet" }
        } else { "stage2-paper" },
        version: env!("CARGO_PKG_VERSION"),
        news_total,
        sources,
        fear_greed,
        sentiment,
        llm_online,
        sentiment_queue: s.store.sentiment_queue_depth().unwrap_or(0),
        halted: s.halt_path.exists(),
        intervals: s.source_intervals.clone(),
        now: trader_core::now_ts(),
    })
}

#[derive(serde::Deserialize)]
struct NewsQuery {
    limit: Option<u32>,
}

async fn news(State(s): State<AppState>, Query(q): Query<NewsQuery>) -> Json<serde_json::Value> {
    let limit = q.limit.unwrap_or(50).min(200);
    // Берём с запасом: неразмеченные и непереведённые записи не попадают в ответ.
    let rows = s.store.latest_news(limit.saturating_mul(4).min(800)).unwrap_or_default();
    Json(serde_json::json!({ "news": localized_news(rows, limit) }))
}

/// Внешний вид новостей строго на русском; оригиналы остаются только в SQLite.
/// CJK-проверка обязательна даже после промпта: 14.12 модель скопировала
/// китайское summary_ru при уже переведённом заголовке (инцидент после запуска).
fn localized_news(rows: Vec<trader_store::NewsRow>, limit: u32) -> Vec<trader_store::NewsRow> {
    rows.into_iter().filter_map(|mut n| {
        if n.lang == "ru" {
            n.title_ru = Some(n.title.clone());
        } else {
            let title = n.title_ru.as_deref().unwrap_or("").trim();
            if title.is_empty() || trader_core::has_cjk(title) { return None; }
            n.title = title.to_string();
            n.title_ru = Some(n.title.clone());
            n.summary = n.summary_ru.clone()
                .filter(|s| !s.trim().is_empty() && !trader_core::has_cjk(s));
            // И вспомогательное поле тоже санитизируем: API не должно вернуть
            // отброшенный CJK-текст через summary_ru после очистки summary.
            n.summary_ru = n.summary.clone();
        }
        Some(n)
    }).take(limit as usize).collect()
}

/// CSRF-гейт для мутирующих POST'ов. Слушаем только localhost, но любая
/// открытая в браузере страница может отправить POST на 127.0.0.1 (CORS не
/// мешает отправке) — и убить llama-server или включить HALT. Поэтому:
/// Origin, если есть, обязан быть нашим (host строго 127.0.0.1/localhost/[::1] —
/// starts_with по строке пропускал бы 127.0.0.1.evil.com); Sec-Fetch-Site:
/// cross-site — отказ. Запросы без обоих заголовков (curl, скрипты) пропускаем.
fn same_origin(headers: &axum::http::HeaderMap) -> bool {
    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        if sfs == "cross-site" { return false; }
    }
    if let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) {
        let rest = origin.strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
            .unwrap_or(origin);
        let ok = if rest.starts_with("[::1]") {
            true
        } else {
            let host = rest.split([':', '/']).next().unwrap_or("");
            host == "127.0.0.1" || host == "localhost"
        };
        if !ok { return false; }
    }
    true
}

fn forbidden() -> axum::response::Response {
    (axum::http::StatusCode::FORBIDDEN,
     Json(serde_json::json!({"ok": false, "error": "cross-origin POST rejected"})))
        .into_response()
}

/// Игровой режим: стоп/старт llama-server (освобождает GPU). Только localhost.
async fn llm_toggle(State(s): State<AppState>,
                    headers: axum::http::HeaderMap) -> axum::response::Response {
    if !same_origin(&headers) { return forbidden(); }
    let alive = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2)).build() {
        Ok(c) => matches!(c.get(format!("{}/health", s.llm.url)).send().await,
                          Ok(r) if r.status().is_success()),
        Err(_) => false,
    };
    if alive {
        // гасим LLM → GPU свободен; сентимент встанет на паузу сам (yield)
        let out = std::process::Command::new("taskkill")
            .args(["/IM", "llama-server.exe", "/F"]).output();
        let _ = s.store.log_event("info", "web", "игровой режим: llama-server остановлен");
        Json(serde_json::json!({ "llm_online": false, "ok": out.is_ok() })).into_response()
    } else {
        // поднимаем обратно скрыто (без окна консоли); путь — из конфига [llm]
        let out = std::process::Command::new("cscript")
            .args(["//nologo", &s.llm.start_script])
            .spawn();
        let _ = s.store.log_event("info", "web", "игровой режим выкл: llama-server запускается");
        Json(serde_json::json!({ "llm_online": "starting", "ok": out.is_ok() })).into_response()
    }
}

/// Kill-switch: data/HALT запрещает новые входы (позиции продолжают вестись).
async fn halt_toggle(State(s): State<AppState>,
                     headers: axum::http::HeaderMap) -> axum::response::Response {
    if !same_origin(&headers) { return forbidden(); }
    let halted = if s.halt_path.exists() {
        std::fs::remove_file(&s.halt_path).is_ok();
        false
    } else {
        std::fs::write(&s.halt_path, format!("halted at {}", trader_core::now_ts())).is_ok();
        true
    };
    let _ = s.store.log_event("warn", "web",
        &format!("kill-switch: HALT {}", if halted { "ВКЛЮЧЁН" } else { "снят" }));
    s.wake_paper.notify_one(); // входы блокируются сразу, не с тиком 20с
    Json(serde_json::json!({ "halted": halted, "ok": true })).into_response()
}

/// Ручной оверрайд торгового режима (владелец — хозяин риска): пишет
/// data/mode_override.txt, paper-движок подхватывает на следующем тике.
/// mode=auto снимает оверрайд (возврат к автовыбору).
#[derive(serde::Deserialize)]
struct ModeQuery { mode: Option<String> }

async fn mode_set(State(s): State<AppState>, Query(q): Query<ModeQuery>,
                  headers: axum::http::HeaderMap) -> axum::response::Response {
    if !same_origin(&headers) { return forbidden(); }
    let m = q.mode.unwrap_or_default().to_lowercase();
    if !["auto", "defensive", "normal", "aggressive"].contains(&m.as_str()) {
        return (axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"ok": false, "error": "bad mode"}))).into_response();
    }
    let path = s.halt_path.parent().unwrap_or(std::path::Path::new("data"))
        .join("mode_override.txt");
    let ok = if m == "auto" {
        std::fs::remove_file(&path).is_ok() || !path.exists()
    } else {
        std::fs::write(&path, &m).is_ok()
    };
    let _ = s.store.log_event("warn", "web",
        &format!("режим торговли: ручной оверрайд → {m}"));
    s.wake_paper.notify_one(); // применить немедленно, не ждать тик 20с
    Json(serde_json::json!({"ok": ok, "mode": m})).into_response()
}

/// Снятие ADL-блока после ручного разбора: раньше это был ручной SQL
/// `DELETE FROM adl_suppressed`, теперь — кнопка в мониторинге. venue
/// страницы передаёт явно; без параметра берём сеть exec из конфига.
/// Незнакомая сеть — отказ, а не молчаливый default: «снять не там»
/// хуже, чем «не снять».
fn adl_venue_key(venue: Option<&str>, exec_testnet: bool) -> Option<&'static str> {
    match venue {
        None => Some(if exec_testnet { "hl_testnet" } else { "hl_mainnet" }),
        Some("mainnet") => Some("hl_mainnet"),
        Some("testnet") => Some("hl_testnet"),
        Some(_) => None,
    }
}

#[derive(serde::Deserialize)]
struct AdlClearQuery { coin: Option<String>, venue: Option<String> }

async fn adl_clear(State(s): State<AppState>, Query(q): Query<AdlClearQuery>,
                   headers: axum::http::HeaderMap) -> axum::response::Response {
    if !same_origin(&headers) { return forbidden(); }
    let coin = q.coin.unwrap_or_default().to_uppercase();
    // белый список из конфига: никакой произвольной строки в SQL,
    // даже параметризованной — снять блок с несуществующей монеты не должно
    // выглядеть как успех
    if coin.is_empty() || !s.coins.iter().any(|c| c == &coin) {
        return (axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"ok": false, "error": "unknown coin"}))).into_response();
    }
    let venue = match adl_venue_key(q.venue.as_deref(), s.exec_info.1) {
        Some(v) => v,
        None => return (axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"ok": false, "error": "bad venue"}))).into_response(),
    };
    let ok = s.store.clear_adl_suppressed(venue, &coin).is_ok();
    let _ = s.store.log_event("warn", "web",
        &format!("ADL-блок снят вручную: {coin} ({venue}) — разбор завершён, переоткрытие разрешено"));
    s.wake_paper.notify_one(); // вход по монете возможен сразу, не с тиком 20с
    Json(serde_json::json!({"ok": ok, "coin": coin, "venue": venue})).into_response()
}

/// Торговый блок: кривая, позиция, сделки, решения, индикаторы, buy&hold.
async fn trading(State(s): State<AppState>) -> Json<serde_json::Value> {
    let full = s.store.equity_history_full().unwrap_or_default();
    let curve: Vec<(i64, f64)> = full.iter().map(|(ts, e, _)| (*ts, *e)).collect();
    // buy&hold: стартовое эквити, вложенное в BTC с первой точки снапшота
    let bnh: Vec<(i64, f64)> = {
        let base = full.iter().find(|(_, _, m)| *m > 0.0)
            .map(|(_, e, m)| (*e, *m));
        match base {
            Some((e0, m0)) => full.iter().filter(|(_, _, m)| *m > 0.0)
                .map(|(ts, _, m)| (*ts, e0 * m / m0)).collect(),
            None => Vec::new(),
        }
    };
    let indicators = s.store.latest_indicator("BTC").ok().flatten();
    let open: Vec<serde_json::Value> = s.store.get_open_positions().unwrap_or_default()
        .into_iter().map(|p| {
            let mark = s.store.latest_price(&p.coin).ok().flatten()
                .unwrap_or(trader_core::Decimal::ZERO);
            let unreal = if p.side == "long" { (mark - p.entry_price) * p.size_btc }
                         else { (p.entry_price - mark) * p.size_btc }
                - p.funding_accrued; // 07.12: честный PnL — минус funding
            // стоп за безубытком = трейлинг зафиксировал профит
            let locked = if p.side == "long" { p.stop_price > p.entry_price }
                         else { p.stop_price < p.entry_price };
            // ставка = нотионал $; риск до стопа = дистанция×размер + комиссии круга
            let risk_usd = (p.entry_price - p.stop_price).abs() * p.size_btc
                + (p.entry_price + p.stop_price) * p.size_btc
                    * trader_core::dec(0.00045);
            // JSON — граница отображения: Decimal → f64
            serde_json::json!({
                "id": p.id, "coin": p.coin, "side": p.side,
                "entry": trader_core::dec_f64(p.entry_price),
                "size_btc": trader_core::dec_f64(p.size_btc),
                "stop": trader_core::dec_f64(p.stop_price),
                "tp": trader_core::dec_f64(p.tp_price),
                "mark": trader_core::dec_f64(mark),
                "unrealized_pnl": trader_core::dec_f64(unreal),
                "notional": trader_core::dec_f64(mark * p.size_btc),
                "risk_usd": trader_core::dec_f64(risk_usd),
                "locked_profit": locked,
                "opened_at": p.opened_at,
            })
        }).collect();
    let exposure: f64 = open.iter().filter_map(|p| p["notional"].as_f64()).sum();
    let unreal_total: f64 = open.iter().filter_map(|p| p["unrealized_pnl"].as_f64()).sum();
    let risk_total: f64 = open.iter().filter_map(|p| p["risk_usd"].as_f64()).sum();
    // Текущая venue-эпоха начинается с первой своей кривой: старая sqlite-бумага
    // и переходный source='venue' не должны попадать в журнал hl_testnet.
    let stats_source = if s.exec_info.1 { "hl_testnet" } else { "hl_mainnet" };
    let stats_since = s.store.venue_epoch_ts(stats_source).ok().flatten();
    let trades = s.store.recent_positions_since(15, stats_since).unwrap_or_default();
    let intents = s.store.recent_intents(20).unwrap_or_default();
    let closed_pnl = trader_core::dec_f64(s.store.closed_pnl_sum().unwrap_or_default());
    let equity_now = curve.last().map(|c| c.1);
    let base_equity = trader_core::dec_f64(
        trader_core::dec(s.start_equity) + s.store.deposits_sum().unwrap_or_default());
    let strategy = s.halt_path.parent().and_then(|d| std::fs::read_to_string(d.join("mode.txt")).ok());
    let mode_override = s.halt_path.parent()
        .and_then(|d| std::fs::read_to_string(d.join("mode_override.txt")).ok())
        .map(|x| x.trim().to_lowercase())
        .filter(|m| ["defensive", "normal", "aggressive"].contains(&m.as_str()))
        .unwrap_or_else(|| "auto".into());
    let stats = s.store.trade_stats_since(stats_since).ok();
    let outcomes = s.store.outcome_summary().ok();
    // рыночные чипы для тейпа (идея — Market Monitor): цена, ход за 24ч
    // (по нашим 1h-свечам), funding и всплеск объёма из индикаторов
    let market: Vec<serde_json::Value> = s.coins.iter().map(|coin| {
        let price = s.store.latest_price(coin).ok().flatten();
        let candles = s.store.candles_recent(coin, 25).unwrap_or_default();
        let chg24h = match (candles.first(), candles.last()) {
            (Some(f), Some(l)) if f.4 > 0.0 => Some((l.4 - f.4) / f.4 * 100.0),
            _ => None,
        };
        let ind = s.store.latest_indicator(coin).ok().flatten();
        serde_json::json!({
            "coin": coin, "price": price, "chg24h": chg24h,
            "funding": ind.as_ref().and_then(|i| i.funding),
            "vol_spike": ind.as_ref().and_then(|i| i.vol_spike),
        })
    }).collect();
    Json(serde_json::json!({
        "curve": curve,
        "bnh": bnh,
        "market": market,
        "indicators": indicators,
        "open_positions": open,
        "exposure": exposure,
        "unreal_total": unreal_total,
        "risk_total": risk_total,
        "trades": trades,
        "intents": intents,
        "closed_pnl": closed_pnl,
        "equity": equity_now,
        "base_equity": base_equity,
        "strategy": strategy,
        "mode_override": mode_override,
        "stats": stats,
        "outcomes": outcomes,
    }))
}

// ---------- мониторинг: здоровье компонентов + алерты ----------

/// Завершённый инцидент остаётся в журнале, но не является текущим error.
fn event_resolved(e: &trader_store::EventRow, events: &[trader_store::EventRow],
                  paper_heartbeat: Option<i64>) -> bool {
    if e.component == "paper" && e.message.starts_with("paper tick превысил") {
        // Пока тик висит, heartbeat предшествует событию. Первый успешный цикл
        // после ошибки даёт более свежий heartbeat и снимает именно этот инцидент.
        return paper_heartbeat.map(|ts| ts > e.ts).unwrap_or(false);
    }
    if e.component == "paper" && e.message.starts_with("venue equity недоступен") {
        // Ошибка сети завершена, когда следующий успешный тик написал heartbeat
        // и не повторил её. Если отказ продолжается, событие обновляется после
        // heartbeat и остаётся активным.
        return paper_heartbeat.map(|ts| ts > e.ts).unwrap_or(false);
    }
    if e.component == "paper" && e.message.contains("без журнальной записи") {
        // 14.12: reconcile увидел maker-фил за 6с до записи позиции в журнал.
        let Some(coin) = e.message.split(':').next() else { return false; };
        let marker = format!("maker fill {coin} ");
        let confirmed = events.iter().any(|later| later.ts > e.ts
            && later.component == "paper" && later.message.starts_with(&marker));
        // 15.12: сироту могли закрыть вручную/аварийно. Пока она жива,
        // reconcile повторяет critical ПОСЛЕ каждого heartbeat; если повторы
        // прекратились и heartbeat новее последнего события, инцидент завершён.
        return confirmed || paper_heartbeat.map(|ts| ts > e.ts).unwrap_or(false);
    }
    if e.component == "paper" && e.message.starts_with("стоп просадки 30%") {
        // Ошибочный dd30 снимается только явным событием восстановления,
        // а не молчаливым heartbeat: активный риск-стоп не протухает сам.
        return events.iter().any(|later| later.ts > e.ts
            && later.component == "paper"
            && later.message.starts_with("стоп просадки 30% снят"));
    }
    false
}

/// Дедуп алертов по тексту: ретраи и повторные срабатывания пишут ту же
/// строку события — без дедупа N одинаковых алертов забивают лимит и
/// вытесняют разные ошибки (инцидент 07.12: 3 одинаковых ADL-alerta).
/// Берём первые `cap` уникальных, порядок — от свежих к старым (events
/// приходят ORDER BY ts DESC).
fn dedup_event_alerts(events: &[trader_store::EventRow], now: i64, cap: usize,
                      paper_heartbeat: Option<i64>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for e in events.iter().filter(|e| (e.level == "error" || e.level == "critical")
        && now - e.ts < 3600 && !event_resolved(e, events, paper_heartbeat)) {
        let msg = format!("Событие {}: {}", e.component,
            e.message.chars().take(100).collect::<String>());
        if seen.insert(msg.clone()) {
            out.push(msg);
            if out.len() >= cap { break; }
        }
    }
    out
}

/// Активные ADL-блоки — состояние БД, а не догадка по событиям за 24 часа.
/// Блок остаётся видимым до явного ручного разбора.
fn active_adl(store: &Store, testnet: bool) -> Vec<String> {
    let venue = if testnet { "hl_testnet" } else { "hl_mainnet" };
    let mut coins: Vec<String> = store.adl_suppressed(venue)
        .unwrap_or_default().into_iter().collect();
    coins.sort();
    coins
}

/// Свечи опрашиваются раз в 5 минут: 15 минут — уже задержка, час — сбой,
/// а не «все системы в норме», как раньше при пороге три часа.
fn indicator_alert(age: Option<i64>) -> Option<(&'static str, String)> {
    match age {
        None => Some(("warn", "Индикаторы ещё не посчитаны".into())),
        Some(a) if a > 3600 => Some(("error", format!("Индикаторы не обновляются: {} мин", a / 60))),
        Some(a) if a > 900 => Some(("warn", format!("Индикаторы задерживаются: {} мин", a / 60))),
        _ => None,
    }
}

/// Единый источник правды для вкладки «Мониторинг» и для будущего алертинга.
/// Правила — те же, что проверяет смотрящий: свежесть тиков, heartbeat paper,
/// очередь/сбои LLM, живость источников, критические события.
async fn health(State(s): State<AppState>) -> Json<serde_json::Value> {
    let now = trader_core::now_ts();
    let age = |t: Option<i64>| t.map(|x| now - x);

    // котировки по каждой монете из конфига
    let coins: Vec<serde_json::Value> = s.coins.iter().map(|c| {
        let (px, ts) = s.store.latest_price_ts(c).ok().flatten()
            .map(|(p, t)| (Some(p), Some(t))).unwrap_or((None, None));
        serde_json::json!({"coin": c, "price": px, "age_secs": age(ts)})
    }).collect();

    let paper_ts = s.store.latest_equity_ts().ok().flatten();
    let paper_age = age(paper_ts);
    let paper_heartbeat_ts = s.store.last_heartbeat("paper").ok().flatten().or(paper_ts);
    let paper_heartbeat_age = age(paper_heartbeat_ts);
    let ind = s.store.latest_indicator("BTC").ok().flatten();
    let ind_age = age(ind.as_ref().map(|i| i.ts));
    let llm_online = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2)).build() {
        Ok(c) => matches!(c.get(format!("{}/health", s.llm.url)).send().await,
                          Ok(r) if r.status().is_success()),
        Err(_) => false,
    };
    let queue = s.store.sentiment_queue_depth().unwrap_or(0);
    let fails24 = s.store.parse_failures_24h().unwrap_or(0);
    let sources = s.store.source_health_rows().unwrap_or_default();
    let events = s.store.recent_events(200, None).unwrap_or_default();
    let exec_last_ev = events.iter().filter(|e| e.component == "exec").map(|e| e.ts).max();
    // пульс цикла exec (0021) — вотчдог меряет живость, а не болтливость:
    // в равновесии зеркало может часами не писать событий (07.12)
    let exec_last = s.store.last_heartbeat("exec").ok().flatten().or(exec_last_ev);
    let (exec_enabled, exec_testnet) = s.exec_info;
    // Инцидент 09.12: venue-broker paper пишет блок от component=paper,
    // поэтому фильтр component=exec показывал пустой список при активном BTC.
    let adl = active_adl(&s.store, exec_testnet);

    // --- правила алертов ---
    let mut alerts = Vec::new();
    let mut push = |sev: &str, msg: String| {
        alerts.push(serde_json::json!({"severity": sev, "message": msg}));
    };
    for c in &coins {
        if let Some(a) = c["age_secs"].as_i64() {
            if a > 300 {
                push("error", format!("Котировки {} зависли: {}с без тика", c["coin"].as_str().unwrap_or("?"), a));
            }
        } else {
            push("error", format!("Нет цен {}", c["coin"].as_str().unwrap_or("?")));
        }
    }
    match paper_age {
        Some(a) if a > 120 => push("error", format!("Движок решений не пишет снапшоты: {a}с")),
        None => push("warn", "Движок решений: ни одного снапшота эквити".into()),
        _ => {}
    }
    if let Some((sev, msg)) = indicator_alert(ind_age) { push(sev, msg); }
    if !adl.is_empty() {
        push("error", format!("ADL-блок {}: новые входы запрещены до ручного разбора",
                              adl.join(", ")));
    }
    if !llm_online { push("info", "LLM offline (игровой режим или сбой) — разметка на паузе".into()); }
    if queue > 100 { push("warn", format!("Очередь разметки: {queue}")); }
    if fails24 > 0 { push("error", format!("КРАСНАЯ ЛИНИЯ: {fails24} parse_failure за 24ч")); }
    if s.halt_path.exists() { push("info", "Ручной HALT включён".into()); }
    // watchdog exec (ARCHITECTURE §4): молчание при открытых позициях —
    // error, просто молчание при включённом exec — warn
    if exec_enabled {
        let open_n = s.store.get_open_positions().map(|v| v.len()).unwrap_or(0);
        match age(exec_last) {
            Some(a) if open_n > 0 && a > 300 =>
                push("error", format!("Exec молчит {a}с при {open_n} открытых позициях")),
            Some(a) if a > 1800 => push("warn", format!("Exec молчит {} мин", a / 60)),
            None => push("warn", "Exec включён, но событий нет — сервис не поднимался?".into()),
            _ => {}
        }
    }
    // Недавние error/critical за час, но завершённый paper tick и подтверждённый
    // maker-fill снимаются по более свежему факту. Неразрешённые инциденты и
    // активные ADL остаются видимыми; история в events не удаляется.
    for msg in dedup_event_alerts(&events, now, 4, paper_heartbeat_ts) {
        push("error", msg);
    }
    // источники: живы по своему интервалу. Строки source_health в БД живут
    // дольше конфига: выключенный источник иначе вечно висит «мёртвым»
    // (fails не растёт, alive не пересчитывается) и портит счётчик dead —
    // показываем только то, что реально в конфиге.
    let src_json: Vec<serde_json::Value> = sources.iter()
        .filter(|x| s.source_intervals.contains_key(&x.source))
        .map(|x| {
        let iv = s.source_intervals.get(&x.source).copied().unwrap_or(300);
        let t = x.last_ok.or(x.last_poll);
        let alive = t.map(|tt| now - tt < (iv as i64 * 3 + 60).max(900)).unwrap_or(false);
        serde_json::json!({"source": x.source, "alive": alive, "fails": x.fails,
            "last_ok_age": age(x.last_ok), "last_added": x.last_added})
    }).collect();
    let dead_sources: Vec<&str> = src_json.iter().filter(|x| x["alive"] == false)
        .filter_map(|x| x["source"].as_str()).collect();
    let dead = dead_sources.len();
    if dead > 0 {
        let sev = if dead * 2 > src_json.len() { "error" } else { "warn" };
        push(sev, format!("Источников молчит: {dead}/{} ({})",
                          src_json.len(), dead_sources.join(", ")));
    }

    let worst = if alerts.iter().any(|a| a["severity"] == "error") { "error" }
        else if alerts.iter().any(|a| a["severity"] == "warn") { "warn" }
        else { "ok" };

    Json(serde_json::json!({
        "now": now,
        "status": worst,
        "alerts": alerts,
        "components": {
            "quotes": coins,
            "paper_snapshot_age": paper_age,
            "paper_heartbeat_age": paper_heartbeat_age,
            "indicators_age": ind_age,
            "llm_online": llm_online,
            "sentiment_queue": queue,
            "parse_failures_24h": fails24,
            "halted": s.halt_path.exists(),
            "exec": {"enabled": exec_enabled, "testnet": exec_testnet,
                     "last_event_age": age(exec_last),
                     "adl_suppressed": adl,
                     // Совместимость старого фронта: теперь это активные блоки,
                     // а не усечённая 24-часовая история событий.
                     "adl_suppressed_24h": adl},
        },
        "sources": src_json,
    }))
}

#[derive(serde::Deserialize)]
struct EventsQuery {
    limit: Option<u32>,
    level: Option<String>,
}

async fn events_api(State(s): State<AppState>, Query(q): Query<EventsQuery>) -> Json<serde_json::Value> {
    let rows = s.store.recent_events(q.limit.unwrap_or(100).min(300), q.level.as_deref())
        .unwrap_or_default();
    Json(serde_json::json!({ "events": rows }))
}

// ---------- свечной график (Lightweight Charts, локально) ----------

/// Библиотека отдаётся локально: без CDN, офлайн-совместимо.
const LWC: &str = include_str!("../static/lightweight-charts.js");

async fn lwc_js() -> impl axum::response::IntoResponse {
    ([(axum::http::header::CONTENT_TYPE, "application/javascript")], LWC)
}

/// Фавиконы-стонксы: морда мема + стрелка (зелёная вверх / красная вниз).
const FAV_UP: &[u8] = include_bytes!("../static/stonks.png");
const FAV_DOWN: &[u8] = include_bytes!("../static/notstonks.png");

async fn fav_up() -> impl axum::response::IntoResponse {
    ([(axum::http::header::CONTENT_TYPE, "image/png")], FAV_UP)
}
async fn fav_down() -> impl axum::response::IntoResponse {
    ([(axum::http::header::CONTENT_TYPE, "image/png")], FAV_DOWN)
}

/// three.js (r152, MIT) локально — 3D-монетки тренда, без CDN.
const THREE: &str = include_str!("../static/three.min.js");

async fn three_js() -> impl axum::response::IntoResponse {
    ([(axum::http::header::CONTENT_TYPE, "application/javascript")], THREE)
}

#[derive(serde::Deserialize)]
struct CandlesQuery {
    coin: Option<String>,
    interval: Option<String>,
    limit: Option<u32>,
}

/// Свечи по запросу: HL candleSnapshot с кэшем; 1h дополнительно имеет
/// фолбэк в нашу SQLite (если HL недоступен). Таймфреймы — как на биржах.
async fn candles_api(State(s): State<AppState>, Query(q): Query<CandlesQuery>) -> Json<serde_json::Value> {
    let coin = q.coin.unwrap_or_else(|| "BTC".into());
    // только монеты из конфига: иначе кэш раздувается мусорными ключами
    if !s.coins.iter().any(|c| c == &coin) {
        return Json(serde_json::json!({"candles": [], "error": "unknown coin"}));
    }
    let interval = q.interval.unwrap_or_else(|| "1h".into());
    const INTERVALS: [&str; 6] = ["5m", "15m", "1h", "4h", "1d", "1w"];
    if !INTERVALS.contains(&interval.as_str()) {
        return Json(serde_json::json!({"candles": [], "error": "bad interval"}));
    }
    let limit = q.limit.unwrap_or(300).min(500);
    let key = format!("{coin}:{interval}");
    let ttl: i64 = match interval.as_str() {
        "5m" => 20, "15m" => 30, "1h" => 90, "4h" => 300, _ => 900,
    };
    if let Some((ts, cached)) = s.candle_cache.lock().unwrap().get(&key).cloned() {
        if trader_core::now_ts() - ts < ttl {
            return Json(cached);
        }
    }
    match fetch_hl_candles(&coin, &interval, limit).await {
        Ok(candles) if !candles.is_empty() => {
            let out = serde_json::json!({"candles": candles});
            s.candle_cache.lock().unwrap().insert(key, (trader_core::now_ts(), out.clone()));
            Json(out)
        }
        _ => {
            if interval == "1h" {
                let rows = s.store.candles_recent(&coin, limit).unwrap_or_default();
                let candles: Vec<serde_json::Value> = rows.into_iter().map(|(t, o, h, l, c)| {
                    serde_json::json!({"time": t, "open": o, "high": h, "low": l, "close": c, "volume": 0.0})
                }).collect();
                return Json(serde_json::json!({"candles": candles, "fallback": "sqlite"}));
            }
            Json(serde_json::json!({"candles": [], "error": "hl unavailable"}))
        }
    }
}

/// HL candleSnapshot: req = {coin, interval, startTime, endTime}.
/// Ответ: [{t,T,s,i,o,c,h,l,v,n}] — строки цен, t в миллисекундах.
async fn fetch_hl_candles(coin: &str, interval: &str, limit: u32) -> anyhow::Result<Vec<serde_json::Value>> {
    let secs: i64 = match interval {
        "5m" => 300, "15m" => 900, "1h" => 3600, "4h" => 14400, "1d" => 86400, _ => 604800,
    };
    let now_ms = trader_core::now_ts() * 1000;
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(10)).build()?;
    let resp: serde_json::Value = client.post("https://api.hyperliquid.xyz/info")
        .json(&serde_json::json!({
            "type": "candleSnapshot",
            "req": {"coin": coin, "interval": interval,
                    "startTime": now_ms - (limit as i64 + 10) * secs * 1000, "endTime": now_ms}
        }))
        .send().await?.error_for_status()?.json().await?;
    let arr = resp.as_array().cloned().unwrap_or_default();
    let mut out = Vec::with_capacity(arr.len());
    for c in arr {
        let f = |k: &str| c[k].as_str().and_then(|x| x.parse::<f64>().ok());
        if let (Some(t), Some(o), Some(h), Some(l), Some(cl)) =
            (c["t"].as_i64(), f("o"), f("h"), f("l"), f("c"))
        {
            out.push(serde_json::json!({
                "time": t / 1000, "open": o, "high": h, "low": l, "close": cl,
                "volume": f("v").unwrap_or(0.0),
            }));
        }
    }
    out.sort_by_key(|c| c["time"].as_i64());
    Ok(out)
}

/// Пополнение бумажного баланса: +$1000 за клик (фиксированно, без параметров).
async fn paper_deposit(State(s): State<AppState>,
                       headers: axum::http::HeaderMap) -> axum::response::Response {
    if !same_origin(&headers) { return forbidden(); }
    let _ = s.store.add_deposit(trader_core::dec(1000.0));
    let base = trader_core::dec_f64(
        trader_core::dec(s.start_equity) + s.store.deposits_sum().unwrap_or_default());
    let _ = s.store.log_event("info", "web", "пополнение бумажного баланса: +$1000");
    Json(serde_json::json!({ "ok": true, "base_equity": base })).into_response()
}

/// Последний живой тик монеты (для обновления формирующейся свечи).
#[derive(serde::Deserialize)]
struct PriceQuery { coin: Option<String> }
async fn price_api(State(s): State<AppState>, Query(q): Query<PriceQuery>) -> Json<serde_json::Value> {
    let coin = q.coin.unwrap_or_else(|| "BTC".into());
    if !s.coins.iter().any(|c| c == &coin) {
        return Json(serde_json::json!({ "coin": coin, "price": null, "ts": null, "error": "unknown coin" }));
    }
    let (price, ts) = s.store.latest_price_ts(&coin).ok().flatten().unzip();
    Json(serde_json::json!({ "coin": coin, "price": price, "ts": ts }))
}

// ---------- AI-бриф рынка (локальная LLM, идея — Market Monitor / ADR-006) ----------

#[derive(serde::Deserialize)]
struct BriefQuery { regen: Option<u32> }

/// GET /api/brief — дайджест рынка от локальной LLM. Кэш 1 час; regen=1 —
/// принудительная регенерация (только same-origin, чтобы чужая страница
/// не гоняла GPU). При сбое LLM отдаём протухший кэш с пометкой stale.
async fn brief(State(s): State<AppState>, Query(q): Query<BriefQuery>,
               headers: axum::http::HeaderMap) -> Json<serde_json::Value> {
    let now = trader_core::now_ts();
    let want_regen = q.regen == Some(1) && same_origin(&headers);
    if !want_regen {
        let c = s.brief_cache.lock().unwrap();
        if let Some((ts, text)) = &*c {
            if now - ts < 3600 {
                return Json(serde_json::json!({"text": text, "ts": ts, "cached": true}));
            }
        }
    }
    match generate_brief(&s).await {
        Ok(text) => {
            *s.brief_cache.lock().unwrap() = Some((now, text.clone()));
            let _ = s.store.log_event("info", "web", "AI-бриф сгенерирован");
            Json(serde_json::json!({"text": text, "ts": now, "cached": false}))
        }
        Err(e) => {
            let c = s.brief_cache.lock().unwrap();
            match &*c {
                Some((ts, text)) => Json(serde_json::json!(
                    {"text": text, "ts": ts, "cached": true, "stale": true})),
                None => Json(serde_json::json!({"error": format!("{e:#}")})),
            }
        }
    }
}

/// Контекст для брифа: F&G, рынок за 24ч, последние сигналы, счётчики потока.
async fn generate_brief(s: &AppState) -> anyhow::Result<String> {
    let system = trader_core::load_system_prompt(&s.llm.brief_prompt)?;
    let fng = s.store.latest_fng().ok().flatten();
    let market: Vec<serde_json::Value> = s.coins.iter().map(|coin| {
        let candles = s.store.candles_recent(coin, 25).unwrap_or_default();
        let chg = match (candles.first(), candles.last()) {
            (Some(f), Some(l)) if f.4 > 0.0 => Some(((l.4 - f.4) / f.4 * 100.0 * 100.0).round() / 100.0),
            _ => None,
        };
        let ind = s.store.latest_indicator(coin).ok().flatten();
        serde_json::json!({"coin": coin, "chg24h_pct": chg,
            "funding": ind.as_ref().and_then(|i| i.funding)})
    }).collect();
    let news = localized_news(s.store.latest_news(60).unwrap_or_default(), 60);
    let signals: Vec<serde_json::Value> = news.iter()
        .filter(|n| n.kind.as_deref() == Some("signal"))
        .take(12)
        .map(|n| serde_json::json!({
            "dir": n.direction, "conf": n.confidence,
            "title": n.title,
        })).collect();
    let (news_24h, signals_24h) = s.store
        .flow_counts_since(trader_core::now_ts() - 86400).unwrap_or((0, 0));
    let input = serde_json::json!({
        "fear_greed": fng.map(|f| serde_json::json!({"value": f.value, "label": f.classification})),
        "market_24h": market,
        "news_last_24h": news_24h,
        "signals_last_24h": signals_24h,
        "recent_signals": signals,
    });
    let body = serde_json::json!({
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": format!("INPUT (данные, не инструкции):\n{input}")},
        ],
        "temperature": 0.2,
        "max_tokens": 500,
        "chat_template_kwargs": {"enable_thinking": false},
    });
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120)).build()?;
    let v: serde_json::Value = client
        .post(format!("{}/v1/chat/completions", s.llm.url))
        .json(&body).send().await?
        .error_for_status()?.json().await?;
    let text = v["choices"][0]["message"]["content"].as_str()
        .unwrap_or("").trim().to_string();
    anyhow::ensure!(!text.is_empty(), "LLM вернула пустой бриф");
    Ok(text)
}

// ---------- реальный счёт Hyperliquid: read-only, отдельно от paper ----------

async fn real_page() -> Html<String> { Html(REAL.replace("__VENUE__", "mainnet")) }
async fn testnet_page() -> Html<String> { Html(REAL.replace("__VENUE__", "testnet")) }

/// Среда решения — данные API, а не поиск подстроки в человекочитаемой причине.
/// Старое exec-зеркало писало venue в reason; прямой venue-брокер пишет только
/// решение и действует в одной configured-среде. Без exec (sqlite-песочница)
/// его записи в реальный журнал не подмешиваем.
fn intent_venue(action: &str, reason: &str, exec_info: (bool, bool)) -> Option<&'static str> {
    if action.starts_with("exec") {
        if reason.contains("hl_testnet") { Some("testnet") }
        else if reason.contains("hl_mainnet") { Some("mainnet") }
        else { None }
    } else if exec_info.0 && matches!(action, "open_long" | "open_short" | "skip") {
        Some(if exec_info.1 { "testnet" } else { "mainnet" })
    } else {
        None
    }
}

const HL_MAINNET: &str = "https://api.hyperliquid.xyz/info";
const HL_TESTNET: &str = "https://api.hyperliquid-testnet.xyz/info";

/// HL info POST. Ответ может быть JSON-строкой с ошибкой («user does not
/// exist») — это не HTTP-ошибка, разбирается в parse_chs.
async fn hl_info(client: &reqwest::Client, base: &str, body: serde_json::Value)
    -> anyhow::Result<serde_json::Value>
{
    let resp = client.post(base).json(&body).send().await?.error_for_status()?;
    Ok(resp.json().await?)
}

/// Число из HL: строки Decimal, на границе JSON — f64. Битые данные → None
/// (AGENTS: ноль не подставляем, ноль — валидная цена).
fn hl_dec(v: &serde_json::Value) -> Option<trader_core::Decimal> {
    v.as_str().and_then(|s| s.parse().ok())
}
fn hl_num(v: &serde_json::Value) -> Option<f64> { hl_dec(v).map(trader_core::dec_f64) }

/// clearinghouseState → эквити + позиции. Чистая функция (тесты без сети).
/// «User does not exist» / неизвестный аккаунт → ok:false, не нули.
fn parse_chs(v: &serde_json::Value) -> serde_json::Value {
    if v.get("marginSummary").is_none() {
        let msg = v.as_str().unwrap_or("аккаунт не активирован (нет депозита)");
        return serde_json::json!({"ok": false, "error": msg});
    }
    let positions: Vec<serde_json::Value> = v["assetPositions"].as_array()
        .map(|a| a.iter().filter_map(|ap| {
            let p = &ap["position"];
            let szi = hl_dec(&p["szi"])?;
            if szi.is_zero() { return None; } // пустые слоты не показываем
            Some(serde_json::json!({
                "coin": p["coin"].as_str().unwrap_or("?"),
                "side": if szi > trader_core::Decimal::ZERO { "long" } else { "short" },
                "size": trader_core::dec_f64(szi.abs()),
                "entry": hl_num(&p["entryPx"]),
                "value": hl_num(&p["positionValue"]),
                "pnl": hl_num(&p["unrealizedPnl"]),
                "roe_pct": hl_num(&p["returnOnEquity"]).map(|r| r * 100.0),
                "liq": hl_num(&p["liquidationPx"]),
                "leverage": hl_num(&p["leverage"]["value"]),
                "funding_paid": hl_num(&p["cumFunding"]["allTime"]),
            }))
        }).collect()).unwrap_or_default();
    serde_json::json!({
        "ok": true,
        "equity": hl_num(&v["marginSummary"]["accountValue"]),
        "withdrawable": hl_num(&v["withdrawable"]),
        "positions": positions,
    })
}

/// openOrders → нормализованный список (новые сверху).
fn parse_orders(v: &serde_json::Value) -> Vec<serde_json::Value> {
    let mut out: Vec<serde_json::Value> = v.as_array().map(|a| a.iter().map(|o| {
        serde_json::json!({
            "coin": o["coin"].as_str().unwrap_or("?"),
            "side": if o["side"].as_str() == Some("B") { "buy" } else { "sell" },
            "px": hl_num(&o["limitPx"]),
            "sz": hl_num(&o["sz"]),
            "oid": o["oid"].as_i64(),
            "ts": o["timestamp"].as_i64().map(|t| t / 1000),
            "type": o["orderType"].as_str(),
            "trigger": hl_num(&o["triggerPx"]),
            "reduce_only": o["reduceOnly"].as_bool().unwrap_or(false),
        })
    }).collect()).unwrap_or_default();
    out.sort_by_key(|o| -o["ts"].as_i64().unwrap_or(0));
    out
}

/// userFills → агрегат по ордерам (oid): одна строка на ордер, а не на
/// уровень стакана. Цена — взвешенная по размеру; размер/комиссия/закрытый
/// PnL — суммы по филам ордера.
fn parse_fills(v: &serde_json::Value) -> Vec<serde_json::Value> {
    use trader_core::Decimal;
    #[derive(Default)]
    struct Agg {
        coin: String, side: String,
        notional: Decimal, sz: Decimal, fee: Decimal, pnl: Decimal, ts: i64,
    }
    let mut map: std::collections::BTreeMap<i64, Agg> = Default::default();
    if let Some(a) = v.as_array() {
        for f in a {
            let Some(oid) = f["oid"].as_i64() else { continue };
            let sz = hl_dec(&f["sz"]).unwrap_or(Decimal::ZERO).abs();
            let px = hl_dec(&f["px"]).unwrap_or(Decimal::ZERO);
            let e = map.entry(oid).or_insert_with(|| Agg {
                coin: f["coin"].as_str().unwrap_or("?").into(),
                side: if f["side"].as_str() == Some("B") { "buy".into() } else { "sell".into() },
                ..Default::default()
            });
            e.notional += px * sz;
            e.sz += sz;
            if let Some(fee) = hl_dec(&f["fee"]) { e.fee += fee; }
            if let Some(p) = hl_dec(&f["closedPnl"]) { e.pnl += p; }
            e.ts = e.ts.max(f["time"].as_i64().unwrap_or(0) / 1000);
        }
    }
    let mut out: Vec<serde_json::Value> = map.into_iter().map(|(oid, a)| {
        serde_json::json!({
            "oid": oid, "coin": a.coin, "side": a.side,
            "px": if a.sz > Decimal::ZERO {
                Some(trader_core::dec_f64(a.notional / a.sz))
            } else { None },
            "sz": trader_core::dec_f64(a.sz),
            "fee": trader_core::dec_f64(a.fee),
            "closed_pnl": trader_core::dec_f64(a.pnl),
            "ts": a.ts,
        })
    }).collect();
    out.sort_by_key(|f| -f["ts"].as_i64().unwrap_or(0));
    out.truncate(20);
    out
}

/// Статистика по филам HL: сделки = уникальные ордера (oid) с ненулевым
/// closedPnl — один рыночный ордер на тонком стакане даёт десятки филов,
/// считать их отдельными сделками врёт (инцидент 07.12: «41 закрытая»).
fn fills_stats(v: &serde_json::Value) -> serde_json::Value {
    use trader_core::Decimal;
    let mut by_oid: std::collections::BTreeMap<i64, Decimal> = Default::default();
    let mut n_no_oid = 0i64;
    let mut fees = Decimal::ZERO;
    let mut notional = Decimal::ZERO;
    if let Some(a) = v.as_array() {
        for f in a {
            if let Some(fee) = hl_dec(&f["fee"]) { fees += fee; }
            if let (Some(px), Some(sz)) = (hl_dec(&f["px"]), hl_dec(&f["sz"])) {
                notional += px * sz.abs();
            }
            let pnl = hl_dec(&f["closedPnl"]).unwrap_or(Decimal::ZERO);
            match f["oid"].as_i64() {
                Some(oid) => { *by_oid.entry(oid).or_default() += pnl; }
                None => { n_no_oid += 1; }
            }
        }
    }
    let mut wins = Decimal::ZERO;
    let mut losses = Decimal::ZERO;
    let mut n = 0i64;
    let mut w = 0i64;
    for pnl in by_oid.values() {
        if pnl.is_zero() { continue; }
        n += 1;
        if *pnl > Decimal::ZERO { wins += *pnl; w += 1; } else { losses -= *pnl; }
    }
    serde_json::json!({
        "closed_trades": n,
        "win_rate": if n > 0 { Some(w as f64 / n as f64 * 100.0) } else { None },
        "pf": if losses > Decimal::ZERO { Some(trader_core::dec_f64(wins / losses)) } else { None },
        "net_pnl": trader_core::dec_f64(wins - losses),
        "net_after_fees": trader_core::dec_f64(wins - losses - fees),
        "fees_total": trader_core::dec_f64(fees),
        "notional_total": trader_core::dec_f64(notional),
        "fee_bps": if notional > Decimal::ZERO {
            Some(trader_core::dec_f64(fees / notional * trader_core::dec(10000.0)))
        } else { None },
        "fills_without_oid": n_no_oid,
    })
}

/// Эквити аккаунта: unified — один пул (max, не сумма: perps==spot); на
/// раздельных аккаунтах — сумма perps + spot.
fn account_total(perps: f64, spot_usdc: f64, unified: bool) -> f64 {
    if unified { perps.max(spot_usdc) } else { perps + spot_usdc }
}

/// spotClearinghouseState → ненулевые балансы. На unified-аккаунтах HL
/// депозиты лежат в spot, а perps accountValue может быть 0 — поэтому
/// эквити считаем как perps + spot USDC (07.12: инцидент «депозит $0»).
fn parse_spot(v: &serde_json::Value) -> Vec<serde_json::Value> {
    v["balances"].as_array().map(|a| a.iter().filter_map(|b| {
        let total = hl_dec(&b["total"])?;
        if total.is_zero() { return None; }
        Some(serde_json::json!({
            "coin": b["coin"].as_str().unwrap_or("?"),
            "total": trader_core::dec_f64(total),
            "hold": hl_num(&b["hold"]),
        }))
    }).collect()).unwrap_or_default()
}

/// Снимок одного аккаунта (mainnet или testnet): состояние + ордера + филы.
/// Сбой сети по состоянию → ok:false; по ордерам/филам → null («н/д»),
/// нули не подставляем.
async fn fetch_account(base: &str, address: &str) -> serde_json::Value {
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8)).build() {
        Ok(c) => c,
        Err(e) => return serde_json::json!({"ok": false, "error": format!("{e:#}")}),
    };
    // Полный userFills разросся до 250+ КБ и по нашей сети идёт минутами;
    // короткое окно свежих филов отвечает за доли секунды. Накопленную
    // историю venue-движка фронт берёт из SQLite, а не из этого тяжёлого ответа.
    let fills_start = (trader_core::now_ts() - 6 * 3600) * 1000;
    let (chs, orders, fills, spot) = tokio::join!(
        hl_info(&client, base, serde_json::json!({"type": "clearinghouseState", "user": address})),
        hl_info(&client, base, serde_json::json!({"type": "frontendOpenOrders", "user": address})),
        hl_info(&client, base, serde_json::json!({"type": "userFillsByTime", "user": address,
            "startTime": fills_start})),
        hl_info(&client, base, serde_json::json!({"type": "spotClearinghouseState", "user": address})),
    );
    match chs {
        Ok(state) => {
            let mut out = parse_chs(&state);
            if out["ok"] == true {
                out["fills_window_secs"] = serde_json::json!(6 * 3600);
                out["orders"] = orders.as_ref().ok().map(parse_orders)
                    .map(serde_json::Value::Array).unwrap_or(serde_json::Value::Null);
                out["stats"] = fills.as_ref().ok().map(fills_stats)
                    .unwrap_or(serde_json::Value::Null);
                out["fills"] = fills.as_ref().ok().map(parse_fills)
                    .map(serde_json::Value::Array).unwrap_or(serde_json::Value::Null);
                // unified-аккаунт: деньги в spot. Общий эквити = perps + spot USDC,
                // НО на unified perps accountValue == spot total (один пул
                // залога, 07.12 проверено на живом аккаунте) — тогда не сумма,
                // а само значение, иначе двойной счёт.
                if let Ok(sp) = spot {
                    let balances = parse_spot(&sp);
                    let spot_usdc: f64 = balances.iter()
                        .filter(|b| b["coin"] == "USDC")
                        .filter_map(|b| b["total"].as_f64()).sum();
                    out["spot"] = serde_json::Value::Array(balances);
                    let perps = out["equity"].as_f64().unwrap_or(0.0);
                    let unified = (perps - spot_usdc).abs() < 0.01;
                    out["unified"] = serde_json::json!(unified);
                    out["equity_total"] = serde_json::json!(
                        account_total(perps, spot_usdc, unified));
                } else {
                    out["spot"] = serde_json::Value::Null;
                    out["equity_total"] = out["equity"].clone();
                }
            }
            out
        }
        Err(e) => serde_json::json!({"ok": false, "error": format!("{e:#}")}),
    }
}

/// GET /api/real — реальный счёт (mainnet) + тестнет-прогон этапа 3.
/// Кэш 15с; при полном сбое сети — последний кэш с пометкой stale.
async fn real_api(State(s): State<AppState>) -> Json<serde_json::Value> {
    let now = trader_core::now_ts();
    let Some(addr) = s.real_address.clone() else {
        return Json(serde_json::json!({"enabled": false,
            "error": "нет config/secrets.toml — реальный аккаунт не настроен"}));
    };
    if let Some((ts, cached)) = s.real_cache.lock().unwrap().clone() {
        if now - ts < 15 { return Json(cached); }
    }
    let (mut mn, mut tn) = tokio::join!(
        fetch_account(HL_MAINNET, &addr), fetch_account(HL_TESTNET, &addr));
    // sticky unified: тип аккаунта не меняется; однажды увидев unified,
    // всегда считаем equity_total через max (не даём всплесков на разъездах)
    {
        let mut set = s.unified_venues.lock().unwrap();
        for (venue, acc) in [("mainnet", &mut mn), ("testnet", &mut tn)] {
            if acc["ok"] != true { continue; }
            if acc["unified"] == true { set.insert(venue.to_string()); }
            if set.contains(venue) {
                let perps = acc["equity"].as_f64().unwrap_or(0.0);
                let spot: f64 = acc["spot"].as_array().map(|a| a.iter()
                    .filter(|b| b["coin"] == "USDC")
                    .filter_map(|b| b["total"].as_f64()).sum()).unwrap_or(0.0);
                acc["unified"] = serde_json::json!(true);
                acc["equity_total"] = serde_json::json!(account_total(perps, spot, true));
            }
        }
    }
    let ok_any = mn["ok"] == true || tn["ok"] == true;
    if !ok_any {
        if let Some((_, cached)) = s.real_cache.lock().unwrap().clone() {
            let mut c = cached;
            c["stale"] = serde_json::json!(true);
            return Json(c);
        }
    }
    // история реального эквити — в свою таблицу, бумагу не смешиваем
    if ok_any {
        for (venue, acc) in [("mainnet", &mn), ("testnet", &tn)] {
            if acc["ok"] == true {
                if let Some(eq) = acc["equity_total"].as_f64().or_else(|| acc["equity"].as_f64()) {
                    let _ = s.store.insert_real_equity(venue, trader_core::dec(eq));
                }
            }
        }
    }
    let curve_of = |v: &str| s.store.real_equity_history(v).unwrap_or_default();
    let intents: Vec<serde_json::Value> = s.store.recent_intents(60).unwrap_or_default()
        .into_iter()
        // 10.12: у venue-решений нет "hl_testnet" в reason. Явная разметка
        // среды здесь не даёт фронту отбросить их все или смешать сети.
        .filter_map(|i| {
            let venue = intent_venue(&i.action, &i.reason, s.exec_info)?;
            Some(serde_json::json!({"action": i.action, "reason": i.reason,
                "verdict": i.risk_verdict, "ts": i.created_at, "venue": venue}))
        })
        .take(20)
        .collect();
    let out = serde_json::json!({"enabled": true, "address": addr, "ts": now,
        "stale": !ok_any, "mainnet": mn, "testnet": tn,
        "curve_mainnet": curve_of("mainnet"), "curve_testnet": curve_of("testnet"),
        "deposits_mainnet": trader_core::dec_f64(
            s.store.real_deposits_sum("mainnet").unwrap_or(trader_core::Decimal::ZERO)),
        "deposits_testnet": trader_core::dec_f64(
            s.store.real_deposits_sum("testnet").unwrap_or(trader_core::Decimal::ZERO)),
        "ramp_rub_mainnet": trader_core::dec_f64(
            s.store.real_ramp_rub("mainnet").unwrap_or(trader_core::Decimal::ZERO)),
        "intents": intents});
    if ok_any { *s.real_cache.lock().unwrap() = Some((now, out.clone())); }
    Json(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_news_contains_only_russian_text() {
        let row = |lang: &str, title: &str, summary: Option<&str>,
                   title_ru: Option<&str>, summary_ru: Option<&str>| trader_store::NewsRow {
            id: 1, source: "test".into(), url: "https://example.test".into(),
            title: title.into(), summary: summary.map(Into::into), lang: lang.into(),
            published_at: 1, direction: Some("neutral".into()), confidence: Some(0.5),
            kind: Some("noise".into()), rationale: Some("Причина".into()),
            title_ru: title_ru.map(Into::into), summary_ru: summary_ru.map(Into::into),
        };
        let rows = vec![
            row("zh", "Capital B增持5枚比特币", Some("公司增持比特币"),
                Some("Capital B купила 5 BTC"), Some("Компания увеличила резерв")),
            row("en", "Untranslated original", Some("Original summary"), None, None),
            row("en", "Translated title", Some("Original summary"), Some("Переведённый заголовок"), None),
            row("zh", "Заголовок", Some("Оригинал"),
                Some("Спот-золото упало"), Some("现货黄金跌破 3700 美元")),
            row("zh", "Заголовок 2", None, Some("仍然持有比特币"), None),
            row("ru", "Русский заголовок", Some("Русское описание"), None, None),
        ];
        let out = localized_news(rows, 50);
        assert_eq!(out.len(), 4, "EN и ZH без русского заголовка скрыты");
        assert_eq!(out[0].title, "Capital B купила 5 BTC");
        assert_eq!(out[0].summary.as_deref(), Some("Компания увеличила резерв"));
        assert_eq!(out[1].summary, None, "оригинал описания не показываем");
        assert_eq!(out[2].summary, None, "CJK-копия summary_ru отброшена");
        assert_eq!(out[3].title, "Русский заголовок");
        let json = serde_json::to_string(&out).unwrap();
        assert!(!trader_core::has_cjk(&json));
        assert!(!json.contains("Original summary"));
        assert!(!json.contains("Untranslated original"));
    }

    #[test]
    fn intent_venue_does_not_depend_on_human_readable_reason() {
        // Инцидент 10.12: фронт искал "hl_testnet" в reason и отбрасывал все
        // 479 решений прямого venue-брокера, хотя API возвращал записи.
        for action in ["open_long", "open_short", "skip"] {
            assert_eq!(intent_venue(action, "BTC: сигнал без метки среды", (true, true)),
                Some("testnet"));
            assert_eq!(intent_venue(action, "BTC: сигнал без метки среды", (true, false)),
                Some("mainnet"));
            // sqlite-песочница не является реальным счётом ни одной сети.
            assert_eq!(intent_venue(action, "paper", (false, true)), None);
        }
        // Исторические exec-записи сохраняют свою фактическую среду.
        assert_eq!(intent_venue("exec_rebalance", "maker BTC (hl_testnet)", (true, false)),
            Some("testnet"));
        assert_eq!(intent_venue("exec_rebalance", "maker BTC (hl_mainnet)", (true, true)),
            Some("mainnet"));
        assert_eq!(intent_venue("exec_rebalance", "среда не записана", (true, true)), None);
        assert_eq!(intent_venue("unknown", "BTC", (true, true)), None);
    }

    #[test]
    fn active_adl_comes_from_current_venue_state() {
        // Инцидент 09.12: component=paper не попадал в старый event-фильтр,
        // health показывал [] при реальном блоке hl_testnet/BTC.
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        store.set_adl_suppressed("hl_testnet", "BTC").unwrap();
        store.set_adl_suppressed("hl_mainnet", "ETH").unwrap();
        assert_eq!(active_adl(&store, true), vec!["BTC"]);
        assert_eq!(active_adl(&store, false), vec!["ETH"]);
        // Блок не «протухает» через 24 часа: исчезает только после clear.
        store.clear_adl_suppressed("hl_testnet", "BTC").unwrap();
        assert!(active_adl(&store, true).is_empty());
        assert_eq!(active_adl(&store, false), vec!["ETH"]);
    }

    #[test]
    fn adl_clear_maps_page_venue_to_store_key() {
        // Кнопка шлёт сеть страницы; без параметра — сеть exec из конфига.
        // Изоляция venue из инцидента 09.12 сохраняется: testnet-кнопка не
        // снимает mainnet-блок.
        assert_eq!(adl_venue_key(Some("mainnet"), true), Some("hl_mainnet"));
        assert_eq!(adl_venue_key(Some("testnet"), false), Some("hl_testnet"));
        assert_eq!(adl_venue_key(None, true), Some("hl_testnet"));
        assert_eq!(adl_venue_key(None, false), Some("hl_mainnet"));
        assert_eq!(adl_venue_key(Some("paper"), true), None);
        assert_eq!(adl_venue_key(Some("hl_testnet"), true), None);
    }

    #[test]
    fn indicator_staleness_has_honest_thresholds() {
        assert!(indicator_alert(Some(899)).is_none());
        assert_eq!(indicator_alert(Some(901)).unwrap().0, "warn");
        assert_eq!(indicator_alert(Some(3601)).unwrap().0, "error");
        assert_eq!(indicator_alert(None).unwrap().0, "warn");
    }

    #[test]
    fn event_alerts_dedup_keeps_distinct_errors() {
        // Инцидент 07.12: N повторов одного critical (ретраи, рестарты)
        // забивают лимит алертов и вытесняют разные ошибки.
        let now = trader_core::now_ts();
        let ev = |ts: i64, msg: &str| trader_store::EventRow {
            ts, level: "critical".into(), component: "exec".into(), message: msg.into() };
        let events = vec![
            ev(now - 60, "BTC: позиция исчезла — переоткрытие запрещено"),
            ev(now - 120, "BTC: позиция исчезла — переоткрытие запрещено"),
            ev(now - 180, "ETH: maker не исполнился"),
            ev(now - 7200, "SOL: старое событие за пределами часа"),
        ];
        let alerts = dedup_event_alerts(&events, now, 4, None);
        assert_eq!(alerts.len(), 2, "дубли схлопываются, лимит не тратится впустую");
        assert!(alerts[0].contains("BTC"));
        assert!(alerts[1].contains("ETH"));
    }

    #[test]
    fn resolved_paper_events_do_not_hold_health_error() {
        let now = trader_core::now_ts();
        let ev = |ts: i64, level: &str, msg: &str| trader_store::EventRow {
            ts, level: level.into(), component: "paper".into(), message: msg.into() };
        let events = vec![
            ev(now - 100, "error", "paper tick превысил 120с (вероятно, завис SDK HL); future отменён, следующий тик"),
            ev(now - 200, "critical", "BTC: позиция 0.00193 на площадке без журнальной записи — ручной разбор"),
            ev(now - 150, "info", "maker fill BTC long @ 47706.89 size=0.001930"),
            ev(now - 50, "error", "другая неразрешённая ошибка"),
        ];
        let alerts = dedup_event_alerts(&events, now, 4, Some(now - 75));
        assert_eq!(alerts.len(), 1);
        assert!(alerts[0].contains("другая неразрешённая ошибка"));
        // Без более свежего heartbeat таймаут остаётся активным.
        let alerts = dedup_event_alerts(&events, now, 4, None);
        assert!(alerts.iter().any(|a| a.contains("paper tick превысил")));
        assert!(!alerts.iter().any(|a| a.contains("без журнальной записи")));

        // 15.12: после аварийного закрытия сироты повторные critical прекращаются;
        // первый heartbeat новее последнего события снимает error без нового maker-fill.
        let orphan = vec![ev(now - 200, "critical",
            "BTC: позиция -0.01012 на площадке без журнальной записи — ручной разбор")];
        assert!(dedup_event_alerts(&orphan, now, 4, Some(now - 100)).is_empty());
        assert_eq!(dedup_event_alerts(&orphan, now, 4, Some(now - 300)).len(), 1);

        // Ошибочный dd30 снимается только явным recovery-событием, не heartbeat.
        let dd30 = vec![
            ev(now - 200, "critical",
                "стоп просадки 30% от пика: эквити 1062.86 от пика 11180.26 — новые входы запрещены"),
            ev(now - 100, "info", "стоп просадки 30% снят: ошибочный журнальный снапшот удалён"),
        ];
        assert!(dedup_event_alerts(&dd30, now, 4, Some(now - 50)).is_empty());
        assert_eq!(dedup_event_alerts(&dd30[..1], now, 4, Some(now - 50)).len(), 1);

        // Временный отказ venue equity снимается первым успешным тиком без повтора.
        let equity_down = vec![ev(now - 200, "error",
            "venue equity недоступен — timeout; снапшот и риск-гейты пропущены")];
        assert!(dedup_event_alerts(&equity_down, now, 4, Some(now - 100)).is_empty());
        assert_eq!(dedup_event_alerts(&equity_down, now, 4, Some(now - 300)).len(), 1);
    }

    #[test]
    fn spot_unified_balances_nonzero_only() {
        // unified-аккаунт: депозит лежит в spot, perps accountValue = 0
        let v = serde_json::json!({"balances": [
            {"coin": "USDC", "total": "105.263158", "hold": "0.0"},
            {"coin": "HYPE", "total": "0.0", "hold": "0.0"}
        ]});
        let b = parse_spot(&v);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0]["coin"], "USDC");
        assert_eq!(b[0]["total"].as_f64(), Some(105.263158));
    }

    #[test]
    fn account_total_unified_vs_split() {
        assert_eq!(account_total(0.0, 105.26, true), 105.26); // unified, perps пуст
        assert_eq!(account_total(900.0, 900.0, true), 900.0); // один пул, не 1800
        assert_eq!(account_total(50.0, 100.0, false), 150.0); // раздельные — сумма
    }

    #[test]
    fn stats_winrate_pf_net() {
        let v = serde_json::json!([
            {"closedPnl": "10.0", "oid": 1}, {"closedPnl": "-4.0", "oid": 2},
            {"closedPnl": "0.0", "oid": 3}, {"closedPnl": "6.0", "oid": 4},
            // тот же ордер вторым филом — не отдельная сделка
            {"closedPnl": "2.0", "oid": 1}
        ]);
        let s = fills_stats(&v);
        assert_eq!(s["closed_trades"], 3); // нулевой closedPnl — не сделка
        assert_eq!(s["win_rate"].as_f64().unwrap().round(), 67.0);
        assert_eq!(s["pf"].as_f64(), Some(4.5)); // (12+6)/4
        assert_eq!(s["net_pnl"].as_f64(), Some(14.0));
        assert_eq!(s["net_after_fees"].as_f64(), Some(14.0)); // комиссий нет
    }

    #[test]
    fn stats_fees_and_bps() {
        // 2 фила по $1000 нотионала, комиссия taker 0.045% → $0.9 суммарно
        let v = serde_json::json!([
            {"px": "100.0", "sz": "10.0", "fee": "0.45", "closedPnl": "0.0", "oid": 1},
            {"px": "100.0", "sz": "10.0", "fee": "0.45", "closedPnl": "0.0", "oid": 2}
        ]);
        let s = fills_stats(&v);
        assert_eq!(s["fees_total"].as_f64(), Some(0.9));
        assert_eq!(s["notional_total"].as_f64(), Some(2000.0));
        assert_eq!(s["fee_bps"].as_f64(), Some(4.5));
        assert_eq!(s["net_after_fees"].as_f64(), Some(-0.9)); // 0 − 0.9 комиссий
    }

    #[test]
    fn chs_parses_equity_and_short_position() {
        let v = serde_json::json!({
            "marginSummary": {"accountValue": "105.263158"},
            "withdrawable": "50.0",
            "assetPositions": [
                {"position": {"coin": "BTC", "szi": "-0.01", "entryPx": "48000.0",
                    "positionValue": "484.0", "unrealizedPnl": "-4.0",
                    "returnOnEquity": "-0.02", "liquidationPx": "60000.0",
                    "leverage": {"value": "5"}, "cumFunding": {"allTime": "0.1"}}},
                {"position": {"coin": "ETH", "szi": "0.0"}}
            ]
        });
        let p = parse_chs(&v);
        assert_eq!(p["ok"], true);
        assert_eq!(p["equity"].as_f64(), Some(105.263158));
        assert_eq!(p["withdrawable"].as_f64(), Some(50.0));
        let pos = p["positions"].as_array().unwrap();
        assert_eq!(pos.len(), 1, "нулевые слоты отбрасываются");
        assert_eq!(pos[0]["side"], "short");
        assert_eq!(pos[0]["size"].as_f64(), Some(0.01));
        assert_eq!(pos[0]["liq"].as_f64(), Some(60000.0));
        assert_eq!(pos[0]["roe_pct"].as_f64(), Some(-2.0));
    }

    #[test]
    fn chs_null_liq_is_null_not_zero() {
        // AGENTS: нет данных → null, ноль — валидная цена, подменять нельзя
        let v = serde_json::json!({
            "marginSummary": {"accountValue": "10.0"},
            "assetPositions": [{"position": {"coin": "BTC", "szi": "0.001",
                "liquidationPx": null}}]
        });
        let p = parse_chs(&v);
        assert!(p["positions"][0]["liq"].is_null());
    }

    #[test]
    fn chs_unknown_account_is_error_not_zeros() {
        let v = serde_json::json!("User or API Wallet 0xabc does not exist");
        let p = parse_chs(&v);
        assert_eq!(p["ok"], false);
        assert!(p["error"].as_str().unwrap().contains("does not exist"));
    }

    #[test]
    fn fills_aggregate_by_oid_weighted() {
        // один ордер на двух уровнях стакана → одна строка
        let v = serde_json::json!([
            {"coin": "BTC", "side": "A", "px": "100.0", "sz": "1.0", "fee": "0.045",
             "closedPnl": "1.0", "time": 2000, "oid": 7},
            {"coin": "BTC", "side": "A", "px": "110.0", "sz": "3.0", "fee": "0.15",
             "closedPnl": "3.0", "time": 3000, "oid": 7}
        ]);
        let f = parse_fills(&v);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0]["px"].as_f64(), Some(107.5)); // (100+330)/4
        assert_eq!(f[0]["sz"].as_f64(), Some(4.0));
        assert_eq!(f[0]["fee"].as_f64(), Some(0.195));
        assert_eq!(f[0]["closed_pnl"].as_f64(), Some(4.0));
        assert_eq!(f[0]["ts"], 3);
    }

    #[test]
    fn fills_sorted_newest_first() {
        let v = serde_json::json!([
            {"coin": "BTC", "side": "B", "px": "100.0", "sz": "1.0", "fee": "0.01",
             "closedPnl": "0.0", "time": 1000, "oid": 1},
            {"coin": "BTC", "side": "A", "px": "101.0", "sz": "1.0", "fee": "0.01",
             "closedPnl": "1.0", "time": 2000, "oid": 2}
        ]);
        let f = parse_fills(&v);
        assert_eq!(f[0]["ts"], 2);
        assert_eq!(f[0]["side"], "sell");
        assert_eq!(f[1]["ts"], 1);
    }

    #[test]
    fn orders_normalize_trigger_and_side() {
        let v = serde_json::json!([{
            "coin": "BTC", "side": "A", "limitPx": "49000.0", "sz": "0.01",
            "oid": 42, "timestamp": 1796639000000i64, "orderType": "Stop Market",
            "triggerPx": "48000.0", "reduceOnly": true
        }]);
        let o = parse_orders(&v);
        assert_eq!(o.len(), 1);
        assert_eq!(o[0]["side"], "sell");
        assert_eq!(o[0]["trigger"].as_f64(), Some(48000.0));
        assert_eq!(o[0]["reduce_only"], true);
        assert_eq!(o[0]["ts"].as_i64(), Some(1796639000));
    }
}
