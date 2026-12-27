//! trader-exec: исполнение на Hyperliquid через официальный Rust SDK (этап 3).
//!
//! По умолчанию ВЫКЛЮЧЕНО (exec.enabled=false). Ключ — agent wallet без права
//! вывода, из config/secrets.toml (в git не попадает). Первый контур — тестнет:
//! проверка сантехники (подпись, ордера, dead man's switch), не экономики
//! (наработки/05 §3.2: тестнет ≠ рынок).
//!
//! Что уже есть: подключение, market open/close, scheduleCancel-heartbeat,
//! trigger-стопы на бирже, dead man's switch, maker-first post-only
//! с фолбэком в рынок, детектор ADL/ликвидации, рестарт без снятия стопов
//! (recover_stops: триггер-стопы — страховка, их не трогаем).
//! Что осознанно НЕТ: reconcile размеров позиций построчно (неттинг HL
//! перекрывает расхождения < min_delta_usd на следующем тике).

use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use trader_core::Config;
use trader_store::Store;
use tracing::{info, warn};

use alloy::primitives::Address;
use alloy::signers::local::PrivateKeySigner;
use hyperliquid_rust_sdk::{
    BaseUrl, ClientCancelRequest, ClientLimit, ClientOrder, ClientOrderRequest, ClientTrigger,
    ExchangeClient, ExchangeDataStatus, ExchangeResponse, ExchangeResponseStatus, InfoClient,
    MarketCloseParams, MarketOrderParams,
};
use uuid::Uuid;

/// Знаковый размер позиции: лонг +, шорт −.
pub fn signed_size(side: &str, size: trader_core::Decimal) -> trader_core::Decimal {
    if side == "long" { size } else { -size }
}

/// План ребаланса зеркала paper→биржа (этап 3). Paper может держать
/// несколько позиций по монете (HL неттит в одну) — цели агрегируются.
/// Возвращает (монета, дельта): дельта > 0 — докупить, < 0 — продать.
/// Дельты дешевле min_delta_usd игнорируются (пыль не гоняем).
/// Чистая функция — сетевая обвязка (market_open/close) поверх неё.
/// Деньги — только Decimal (AGENTS; до этапа 4 был f64 — закрыто 07.12).
pub fn plan_rebalance(
    targets: &[(String, trader_core::Decimal)],
    actual: &[(String, trader_core::Decimal)],
    min_delta_usd: trader_core::Decimal,
    price: impl Fn(&str) -> Option<trader_core::Decimal>,
) -> Vec<(String, trader_core::Decimal)> {
    use trader_core::Decimal;
    use std::collections::BTreeMap;
    let mut t: BTreeMap<String, Decimal> = BTreeMap::new();
    for (c, s) in targets { *t.entry(c.clone()).or_default() += s; }
    let mut a: BTreeMap<String, Decimal> = BTreeMap::new();
    for (c, s) in actual { *a.entry(c.clone()).or_default() += s; }
    // монета есть на бирже, но нет цели → цель 0 (закрыть: зеркало не должно
    // держать ничего, чего нет в paper)
    for c in a.keys() { t.entry(c.clone()).or_default(); }
    t.into_iter().filter_map(|(coin, target)| {
        let cur = a.get(&coin).copied().unwrap_or(Decimal::ZERO);
        let delta = target - cur;
        let px = price(&coin).unwrap_or(Decimal::ZERO);
        if px > Decimal::ZERO && (delta * px).abs() >= min_delta_usd {
            Some((coin, delta))
        } else {
            None
        }
    }).collect()
}

/// Секреты из config/secrets.toml. Права файла — только владелец;
/// в логах ключ не печатается нигде (только факт подключения).
#[derive(serde::Deserialize)]
struct Secrets {
    hl_private_key: String,
}

/// Адрес аккаунта HL из secrets (единственный источник правды — ключ).
/// Read-only использование (дашборд реального счёта): без сети и подписи.
pub fn account_address(secrets_path: &str) -> Result<String> {
    let raw = std::fs::read_to_string(secrets_path)
        .with_context(|| format!("нет {secrets_path}"))?;
    let secrets: Secrets = toml::from_str(&raw).context("битый secrets.toml")?;
    let wallet: PrivateKeySigner = secrets.hl_private_key.trim().parse()
        .context("hl_private_key: не валидный hex-ключ")?;
    Ok(wallet.address().to_string())
}

pub struct HlVenue {
    client: ExchangeClient,
    info: InfoClient,
    address: Address,
    /// coin → szDecimals из meta (округление размеров под лот биржи)
    sz_dec: HashMap<String, u32>,
    testnet: bool,
}

/// Детерминированный cloid: один и тот же (tag, coin, size, окно) даёт один
/// и тот же UUID — повторная отправка после таймаута не создаёт дубль ордера.
/// size — Decimal (нормализованная строка, без f64-артефактов).
fn cloid_uuid(tag: &str, coin: &str, size: trader_core::Decimal, window: i64) -> Uuid {
    let s = format!("{tag}|{coin}|{}|{window}", size.normalize());
    fn fnv(s: &str, seed: u64) -> u64 {
        let mut h = seed;
        for b in s.as_bytes() { h ^= *b as u64; h = h.wrapping_mul(0x100000001b3); }
        h
    }
    let a = fnv(&s, 0xcbf29ce484222325);
    let b = fnv(&s, 0x9e3779b97f4a7c15);
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&a.to_be_bytes());
    bytes[8..].copy_from_slice(&b.to_be_bytes());
    Uuid::from_bytes(bytes)
}

/// Случайный cloid для ордеров вне дедуп-окна 5 мин (venue-брокер paper
/// исполняет решение один раз; детерминированность окна не нужна).
pub fn gen_cloid() -> Uuid { Uuid::new_v4() }

/// Детерминированный cloid по внешнему ключу решения (news_id / id позиции):
/// повтор после таймаута шлёт тот же UUID — биржа отклонит как дубль,
/// а не создаст вторую позицию (AGENTS: идемпотентность ордеров).
pub fn det_cloid(tag: &str, coin: &str, key: i64) -> Uuid {
    cloid_uuid(tag, coin, trader_core::Decimal::from(key), 0)
}

/// Правила цены HL: ≤5 значащих цифр, десятичных знаков ≤ 6 − szDecimals.
/// Decimal, без f64-округления: порядок величины считаем циклом по степеням
/// 10 (rust_decimal без log10).
fn round_px_rules(sz_dec: u32, px: trader_core::Decimal) -> trader_core::Decimal {
    use trader_core::Decimal;
    let ten = Decimal::from(10);
    if px <= Decimal::ZERO { return Decimal::ZERO; }
    let d = (6 - sz_dec as i32).max(0);
    // порядок величины: mag = floor(log10(px))
    let mut mag = 0i32;
    let mut m = Decimal::ONE;
    if px >= Decimal::ONE {
        while px >= m * ten { m *= ten; mag += 1; }
    } else {
        while px < m { m /= ten; mag -= 1; }
    }
    // шаг 5-й значащей цифры = 10^(mag-4), знаков после запятой ≤ d
    let mut step = Decimal::ONE;
    let mut n = mag - 4;
    while n > 0 { step *= ten; n -= 1; }
    while n < 0 { step /= ten; n += 1; }
    let p5 = (px / step).round() * step;
    let mut dm = Decimal::ONE;
    for _ in 0..d { dm *= ten; }
    (p5 * dm).round() / dm
}

/// Ok от биржи может нести per-order ошибку (ExchangeDataStatus::Error) —
/// например IOC не совпал на тонком стакане тестнета. Раньше это считалось
/// успехом: ордер «filled», позиция не менялась, зеркало гоняло ту же дельту
/// по кругу (инцидент 07.12). Ошибку вытаскиваем наружу.
///
/// Возвращаем и факт исполнения (totalSz, avgPx из Filled): раньше фил
/// записывался плановым размером по mark-цене, а тонкий стакан тестнета
/// исполняет IOC частично — бухгалтерия расходилась с биржей (07.12: филы
/// 0.25/0.13 вместо 0.46/0.21) и paper-PnL по исполнению был не узнать.
fn check_statuses(resp: &ExchangeResponse) -> Result<Option<(trader_core::Decimal, trader_core::Decimal)>> {
    let mut filled = None;
    if let Some(data) = &resp.data {
        for st in &data.statuses {
            match st {
                ExchangeDataStatus::Error(e) => anyhow::bail!("биржа: {e}"),
                ExchangeDataStatus::Filled(f) => {
                    if let (Ok(sz), Ok(px)) = (f.total_sz.parse(), f.avg_px.parse()) {
                        filled = Some((sz, px));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(filled)
}

/// Правило дедупа повторной отправки в окне 5 мин (cloid детерминирован).
/// «Живые» (resting/sent) и исполненные (filled) блокируют повтор — ордер
/// на бирже есть или уже отработал. «cancelled» (сняли сами, ордера нет)
/// НЕ блокирует: иначе фантомная запись держала бы дельту без ордера до
/// смены окна (ревью 07.12). «rejected» блокирует сознательно: постоянная
/// ошибка тонкого стакана тестнета превратила бы повторы в churn (инцидент
/// 07.12) — расхождение доезжает по свежему actual после смены окна.
fn blocks_resend(status: Option<&str>) -> bool {
    matches!(status, Some("resting" | "sent" | "filled" | "rejected"))
}

/// HL возвращает cloid как "0x"+hex без дефисов; в БД — uuid с дефисами.
/// Приводим к каноническому виду, чтобы сопоставлять с client_oid.
fn norm_cloid(raw: &str) -> Option<String> {
    Uuid::parse_str(raw.strip_prefix("0x").unwrap_or(raw)).ok().map(|u| u.to_string())
}

/// Число из сырого JSON HL (строка Decimal) → f64 на границе отображения.
fn jnum(v: &serde_json::Value) -> Option<f64> {
    v.as_str().and_then(|s| s.parse::<trader_core::Decimal>().ok())
        .map(trader_core::dec_f64)
}

/// Строка HL → Decimal (деньги, без f64).
fn jdec(v: &serde_json::Value) -> Option<trader_core::Decimal> {
    v.as_str().and_then(|s| s.parse::<trader_core::Decimal>().ok())
}

/// Разбор openOrders на старте: oid «обычных» лимиток на отмену (остатки
/// maker-входов прошлых сессий) и висящие триггер-стопы для восстановления
/// карты stops. Чистая функция (тест без сети). Не-Limit и не-триггер не
/// трогаем: безопаснее оставить, чем снять чужую страховку.
fn split_open_orders(orders: &[serde_json::Value])
    -> (Vec<(String, u64)>, Vec<(String, trader_core::Decimal, trader_core::Decimal)>)
{
    let mut cancel = Vec::new();
    let mut stops = Vec::new();
    for o in orders {
        let Some(oid) = o["oid"].as_u64() else { continue };
        let coin = o["coin"].as_str().unwrap_or("?").to_string();
        match o["orderType"].as_str().unwrap_or("") {
            "Limit" => cancel.push((coin, oid)),
            ty if ty.starts_with("Stop") || ty.starts_with("Take Profit") => {
                if let (Some(px), Some(sz)) = (jdec(&o["triggerPx"]), jdec(&o["sz"])) {
                    stops.push((coin, px, sz));
                }
            }
            _ => {}
        }
    }
    (cancel, stops)
}

/// Read-only разбор триггеров для ensure-stop. Некорректные значения
/// пропускаем: ноль как валидная цена не подставляется.
fn stop_order_rows(orders: &[serde_json::Value], coin: &str)
    -> Vec<(u64, trader_core::Decimal, trader_core::Decimal)> {
    orders.iter().filter_map(|o| {
        if o["coin"].as_str() != Some(coin) { return None; }
        let ty = o["orderType"].as_str().unwrap_or("");
        if !(ty.starts_with("Stop") || ty.starts_with("Take Profit")) { return None; }
        Some((o["oid"].as_u64()?, jdec(&o["triggerPx"])?, jdec(&o["sz"])?))
    }).collect()
}

fn is_missing_order_text(text: &str) -> bool {
    let t = text.to_lowercase();
    t.contains("not found") || t.contains("does not exist") || t.contains("already cancelled")
}

fn is_missing_order(error: &anyhow::Error) -> bool {
    is_missing_order_text(&format!("{error:#}"))
}

/// Работающий maker-ордер (post-only): когда поставлен, какую дельту нёс,
/// нетто-позиция монеты на бирже до постановки (для детекта исполнения по
/// сдвигу actual — openOrders не даёт размер фила) и строка в orders.
#[derive(Clone)]
struct MakerEntry {
    placed_ts: i64,
    delta: trader_core::Decimal,
    actual_before: trader_core::Decimal,
    order_id: i64,
}

impl HlVenue {
    /// Подключение к HL. testnet=true по умолчанию; mainnet — только этап 4.
    /// Контур perp-only. Не используем ExchangeClient::new: он обязательно
    /// скачивает spotMeta (~442 КБ) ради спотовых индексов, которые здесь не
    /// нужны. Медленный spotMeta 09.12 блокировал connect даже при живом
    /// user_state. Подпись и perp-индексы — штатные SDK, без обхода.
    pub async fn connect(key_hex: &str, testnet: bool) -> Result<Self> {
        let wallet: PrivateKeySigner = key_hex.trim().parse()
            .context("hl_private_key: не валидный hex-ключ")?;
        let address = wallet.address();
        let url = if testnet { BaseUrl::Testnet } else { BaseUrl::Mainnet };
        let info = InfoClient::new(None, Some(url)).await.context("InfoClient::new")?;
        let meta = info.meta().await.context("perp meta")?;
        let sz_dec = meta.universe.iter()
            .map(|a| (a.name.clone(), a.sz_decimals)).collect();
        let coin_to_asset = meta.universe.iter().enumerate()
            .map(|(i, a)| (a.name.clone(), i as u32)).collect();
        // HttpClient того же SDK и той же сети; отдельный InfoClient нужен
        // только как конструктор, потому что модуль req в SDK приватный.
        let exchange_info = InfoClient::new(None, Some(url)).await
            .context("InfoClient::new (exchange)")?;
        let client = ExchangeClient {
            http_client: exchange_info.http_client,
            wallet,
            meta,
            vault_address: None,
            coin_to_asset,
        };
        Ok(Self { client, info, address, sz_dec, testnet })
    }

    /// Округление размера под лот биржи (szDecimals); 0 = меньше лота.
    /// Decimal: floor по десятичным знакам лота, f64 — только на границе SDK.
    fn round_sz(&self, coin: &str, sz: trader_core::Decimal) -> trader_core::Decimal {
        use trader_core::Decimal;
        let d = *self.sz_dec.get(coin).unwrap_or(&4);
        let mut m = Decimal::ONE;
        for _ in 0..d { m *= Decimal::from(10); }
        (sz * m).floor() / m
    }

    /// Округление цены под правила HL: ≤5 значащих цифр, десятичных знаков
    /// ≤ 6 − szDecimals.
    fn round_px(&self, coin: &str, px: trader_core::Decimal) -> trader_core::Decimal {
        round_px_rules(*self.sz_dec.get(coin).unwrap_or(&4), px)
    }

    /// Параметры журнального стопа в каноне HL. Сравнивать сырой Decimal
    /// нельзя: 58.347168 на бирже = 58.347, иначе ensure-stop плодит дубли.
    pub fn normalize_stop(&self, coin: &str, px: trader_core::Decimal,
                          sz: trader_core::Decimal)
        -> (trader_core::Decimal, trader_core::Decimal) {
        (self.round_px(coin, px), self.round_sz(coin, sz))
    }

    /// Maker-first: post-only лимит (tif=Alo) на 5 бпс лучше референса.
    /// Taker 0.045% + проскальзывание → maker 0.015% без проскальзывания.
    /// Отклонение биржей (пересёк бы стакан) = ошибка → вызывающий решает
    /// про фолбэк в рынок. f64 — только на границе SDK (dec_f64).
    pub async fn maker_delta(&self, coin: &str, delta: trader_core::Decimal,
                             ref_px: trader_core::Decimal, cloid: Uuid) -> Result<trader_core::Decimal> {
        use trader_core::{Decimal, dec, dec_f64};
        let sz = self.round_sz(coin, delta.abs());
        anyhow::ensure!(sz > Decimal::ZERO, "дельта меньше лота");
        let is_buy = delta > Decimal::ZERO;
        let raw = if is_buy { ref_px * dec(0.9995) } else { ref_px * dec(1.0005) };
        let px = self.round_px(coin, raw);
        anyhow::ensure!(px > Decimal::ZERO, "нет референс-цены для maker-ордера");
        let req = ClientOrderRequest {
            asset: coin.to_string(), is_buy, reduce_only: false,
            limit_px: dec_f64(px), sz: dec_f64(sz), cloid: Some(cloid),
            order_type: ClientOrder::Limit(ClientLimit { tif: "Alo".to_string() }),
        };
        match self.client.order(req, None).await.context("order Alo")? {
            ExchangeResponseStatus::Ok(r) => { check_statuses(&r)?; Ok(px) },
            ExchangeResponseStatus::Err(e) => anyhow::bail!("maker отклонён: {e}"),
        }
    }

    /// Пост-онли лимит по ТОЧНОЙ цене (maker-вход venue-брокера paper,
    /// ADR-0008): заявка ложится на биржу и ждёт, taker — только фолбэк.
    /// Отклонение (пересёк бы стакан) = Err — вызывающий решает, ждать
    /// касания или уходить в рынок. f64 — только на границе SDK.
    pub async fn place_limit(&self, coin: &str, is_buy: bool,
                             size: trader_core::Decimal, px: trader_core::Decimal,
                             cloid: Uuid) -> Result<()> {
        use trader_core::{Decimal, dec_f64};
        let sz = self.round_sz(coin, size);
        anyhow::ensure!(sz > Decimal::ZERO, "размер меньше лота");
        let px = self.round_px(coin, px);
        anyhow::ensure!(px > Decimal::ZERO, "битая цена лимита");
        let req = ClientOrderRequest {
            asset: coin.to_string(), is_buy, reduce_only: false,
            limit_px: dec_f64(px), sz: dec_f64(sz), cloid: Some(cloid),
            order_type: ClientOrder::Limit(ClientLimit { tif: "Alo".to_string() }),
        };
        match self.client.order(req, None).await.context("limit Alo")? {
            ExchangeResponseStatus::Ok(r) => { check_statuses(&r)?; Ok(()) },
            ExchangeResponseStatus::Err(e) => anyhow::bail!("лимит отклонён: {e}"),
        }
    }

    /// Эквити аккаунта для сайзинга. Unified-акаунт HL: perps accountValue и
    /// spot USDC — один пул, но accountValue=0, пока нет perps-активности.
    /// Поэтому max, а не сумма (07.12 проверено на обоих наших аккаунтах).
    /// Decimal: парсинг строк HL напрямую, без f64.
    pub async fn account_equity(&self) -> Result<trader_core::Decimal> {
        use trader_core::Decimal;
        let st = self.info.user_state(self.address).await.context("user_state")?;
        let perps: Decimal = st.margin_summary.account_value.parse().context("accountValue")?;
        let balances = self.info.user_token_balances(self.address).await
            .context("user_token_balances")?;
        let mut spot = Decimal::ZERO;
        for b in balances.balances.iter().filter(|b| b.coin == "USDC") {
            // битая строка баланса — warn, не молчаливый ноль (AGENTS)
            match b.total.parse::<Decimal>() {
                Ok(v) => spot += v,
                Err(e) => warn!(error = %e, "exec: битый баланс USDC"),
            }
        }
        Ok(perps.max(spot))
    }

    /// Открытые позиции на бирже: (монета, знаковый размер szi), Decimal.
    pub async fn exchange_positions(&self) -> Result<Vec<(String, trader_core::Decimal)>> {
        let st = self.info.user_state(self.address).await.context("user_state")?;
        Ok(st.asset_positions.iter().filter_map(|ap| {
            let szi: trader_core::Decimal = ap.position.szi.parse().ok()?;
            if szi.abs() < trader_core::Decimal::new(1, 10) { None }
            else { Some((ap.position.coin.clone(), szi)) }
        }).collect())
    }

    /// Рыночный ордер на дельту (HL неттит позиции): delta>0 — buy, <0 — sell.
    /// Возвращает факт исполнения (size, avg_px) из ответа биржи; None —
    /// ответ без блока Filled (маловероятно, но не падаем: сверка пойдёт
    /// по actual на следующем тике).
    /// f64 — только на границе SDK.
    pub async fn market_delta(&self, coin: &str, delta: trader_core::Decimal, cloid: Uuid)
        -> Result<Option<(trader_core::Decimal, trader_core::Decimal)>>
    {
        use trader_core::{Decimal, dec_f64};
        let sz = self.round_sz(coin, delta.abs());
        anyhow::ensure!(sz > Decimal::ZERO, "дельта меньше лота");
        let params = MarketOrderParams {
            asset: coin, is_buy: delta > Decimal::ZERO, sz: dec_f64(sz),
            px: None, slippage: Some(0.01), cloid: Some(cloid), wallet: None,
        };
        match self.client.market_open(params).await.context("market_open")? {
            ExchangeResponseStatus::Ok(r) => check_statuses(&r),
            ExchangeResponseStatus::Err(e) => anyhow::bail!("биржа отклонила: {e}"),
        }
    }

    /// Частичное рыночное закрытие позиции. SDK `market_close` всегда шлёт
    /// reduce-only IOC и сам определяет сторону по фактической позиции, поэтому
    /// ошибка журнала не может перевернуть позицию на площадке (инцидент 15.12).
    /// Возвращает факт исполнения (size, avg_px), как market_delta.
    pub async fn market_close_size(&self, coin: &str, size: trader_core::Decimal, cloid: Uuid)
        -> Result<Option<(trader_core::Decimal, trader_core::Decimal)>>
    {
        use trader_core::{Decimal, dec_f64};
        let sz = self.round_sz(coin, size);
        anyhow::ensure!(sz > Decimal::ZERO, "размер закрытия меньше лота");
        let params = MarketCloseParams {
            asset: coin, sz: Some(dec_f64(sz)), px: None, slippage: Some(0.01),
            cloid: Some(cloid), wallet: None,
        };
        match self.client.market_close(params).await.context("market_close")? {
            ExchangeResponseStatus::Ok(r) => check_statuses(&r),
            ExchangeResponseStatus::Err(e) => anyhow::bail!("биржа отклонила: {e}"),
        }
    }

    async fn cancel_oid(&self, coin: &str, oid: u64) -> Result<()> {
        // Ошибка отмены больше не прячется: иначе partial-fill flow мог
        // принять позицию, пока остаток заявки продолжает стоять на бирже.
        match self.client.cancel(ClientCancelRequest { asset: coin.to_string(), oid }, None)
            .await.context("cancel")? {
            ExchangeResponseStatus::Ok(r) => match check_statuses(&r) {
                Ok(_) => Ok(()),
                Err(e) if is_missing_order(&e) => Ok(()),
                Err(e) => Err(e),
            },
            ExchangeResponseStatus::Err(e) if is_missing_order_text(&e) => Ok(()),
            ExchangeResponseStatus::Err(e) => anyhow::bail!("cancel {coin}/{oid}: {e}"),
        }
    }

    /// Отмена конкретного oid (ensure-stop убирает только найденный дубль,
    /// не трогая остальные заявки и стопы монеты).
    pub async fn cancel_order_id(&self, coin: &str, oid: u64) -> Result<()> {
        self.cancel_oid(coin, oid).await
    }

    /// Отменить все открытые ордера аккаунта (чистый старт зеркала).
    pub async fn cancel_all_open(&self) -> Result<usize> {
        let orders = self.info.open_orders(self.address).await.context("open_orders")?;
        let n = orders.len();
        for o in orders { self.cancel_oid(&o.coin, o.oid).await?; }
        Ok(n)
    }

    /// Снять открытые ордера по монете. Любой отказ = Err: успешный
    /// «частичный cancel» не должен выглядеть как безопасное завершение.
    pub async fn cancel_coin_orders(&self, coin: &str) -> Result<usize> {
        let orders = self.info.open_orders(self.address).await.context("open_orders")?;
        let mut n = 0;
        for o in orders.iter().filter(|o| o.coin == coin) {
            self.cancel_oid(&o.coin, o.oid).await?;
            n += 1;
        }
        Ok(n)
    }

    /// cloids висящих ордеров в каноническом виде (uuid с дефисами).
    /// По ним узнаём судьбу нашего maker-ордера, не разбирая типы ордеров.
    pub async fn open_order_cloids(&self) -> Result<std::collections::HashSet<String>> {
        let orders = self.info.open_orders(self.address).await.context("open_orders")?;
        Ok(orders.into_iter().filter_map(|o| o.cloid).filter_map(|c| norm_cloid(&c)).collect())
    }

    async fn open_orders_raw(&self) -> Result<Vec<serde_json::Value>> {
        let url = if self.testnet {
            "https://api.hyperliquid-testnet.xyz/info"
        } else {
            "https://api.hyperliquid.xyz/info"
        };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10)).build().context("reqwest")?;
        // openOrders больше не содержит orderType/triggerPx; без них ensure-stop
        // считал список стопов пустым и плодил дубли. Нужен frontendOpenOrders.
        let v: serde_json::Value = client.post(url)
            .json(&serde_json::json!({"type": "frontendOpenOrders", "user": self.address.to_string()}))
            .send().await.context("frontendOpenOrders")?
            .error_for_status().context("frontendOpenOrders http")?.json().await
            .context("frontendOpenOrders json")?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    /// Фактические reduce-only триггеры по монете: (oid, triggerPx, size).
    /// Используется paper для идемпотентного ensure-stop каждый тик.
    pub async fn stop_orders(&self, coin: &str)
        -> Result<Vec<(u64, trader_core::Decimal, trader_core::Decimal)>> {
        Ok(stop_order_rows(&self.open_orders_raw().await?, coin))
    }

    /// Чистый старт БЕЗ снятия страховки. Раньше старт делал cancel_all_open:
    /// каждый рестарт супервизора (connect-ошибка → return → рестарт) снимал
    /// и триггер-стопы, и позиция жила без страховки до первого тика зеркала,
    /// а dead man's switch на свежем аккаунте недоступен (< $1M оборота).
    /// Теперь: снимаем только «обычные» лимитки (остатки maker-входов),
    /// триггер-стопы оставляем и возвращаем для восстановления карты stops.
    /// Возвращает (сколько сняли, карта стопов, cloids снятых — для БД).
    /// SDK open_orders не отдаёт тип ордера — читаем info напрямую.
    pub async fn recover_stops(&self)
        -> Result<(usize, HashMap<String, (trader_core::Decimal, trader_core::Decimal)>, Vec<String>)>
    {
        let arr = self.open_orders_raw().await?;
        let (to_cancel, stops) = split_open_orders(&arr);
        let mut cloids = Vec::new();
        for (coin, oid) in &to_cancel {
            if let Some(c) = arr.iter().find(|o| o["oid"].as_u64() == Some(*oid))
                .and_then(|o| o["cloid"].as_str()).and_then(norm_cloid) {
                cloids.push(c);
            }
            self.cancel_oid(coin, *oid).await?;
        }
        Ok((to_cancel.len(), stops.into_iter().map(|(c, px, sz)| (c, (px, sz))).collect(), cloids))
    }

    /// Триггер-стоп (reduce-only, market) на уровне stop_px. Лимит с запасом
    /// 10% от триггера — стоп исполняется рынком, лимит лишь защита от флеша.
    /// Цены округляются под правила HL (07.12: сырые f64 отклонялись
    /// «Order has invalid price»). Decimal, f64 — только на границе SDK.
    pub async fn place_stop(&self, coin: &str, is_long: bool, size: trader_core::Decimal,
                            stop_px: trader_core::Decimal, cloid: Uuid) -> Result<()> {
        use trader_core::{Decimal, dec, dec_f64};
        let sz = self.round_sz(coin, size);
        anyhow::ensure!(sz > Decimal::ZERO, "стоп меньше лота");
        let stop_px = self.round_px(coin, stop_px);
        let limit_px = self.round_px(coin,
            if is_long { stop_px * dec(0.9) } else { stop_px * dec(1.1) });
        anyhow::ensure!(stop_px > Decimal::ZERO && limit_px > Decimal::ZERO,
                        "битая цена стопа");
        let req = ClientOrderRequest {
            asset: coin.to_string(),
            is_buy: !is_long,
            reduce_only: true,
            limit_px: dec_f64(limit_px),
            sz: dec_f64(sz),
            cloid: Some(cloid),
            order_type: ClientOrder::Trigger(ClientTrigger {
                is_market: true, trigger_px: dec_f64(stop_px), tpsl: "sl".to_string(),
            }),
        };
        match self.client.order(req, None).await.context("order trigger")? {
            ExchangeResponseStatus::Ok(r) => { check_statuses(&r)?; Ok(()) },
            ExchangeResponseStatus::Err(e) => anyhow::bail!("стоп отклонён: {e}"),
        }
    }

    /// Рыночный вход. slippage 1% — защита от исполнения «куда угодно».
    pub async fn market_open(&self, asset: &str, is_buy: bool, sz: f64) -> Result<String> {
        let params = MarketOrderParams {
            asset, is_buy, sz, px: None, slippage: Some(0.01),
            cloid: None, wallet: None,
        };
        let resp = self.client.market_open(params).await
            .context("market_open")?;
        Ok(format!("{resp:?}"))
    }

    /// Полное рыночное закрытие позиции по активу.
    pub async fn market_close_all(&self, asset: &str) -> Result<String> {
        let params = MarketCloseParams {
            asset, sz: None, px: None, slippage: Some(0.01),
            cloid: None, wallet: None,
        };
        let resp = self.client.market_close(params).await
            .context("market_close")?;
        Ok(format!("{resp:?}"))
    }

    /// Dead man's switch: «отмени все открытые ордера в момент now+after»,
    /// если бот не продлит. Heartbeat каждые 60с (dead_man_secs=300).
    pub async fn dead_man_heartbeat(&self, after_secs: u64) -> Result<()> {
        let at = (trader_core::now_ts() as u64 + after_secs) * 1000; // миллисекунды
        let resp = self.client.schedule_cancel(Some(at), None).await
            .context("schedule_cancel")?;
        match resp {
            ExchangeResponseStatus::Ok(_) => Ok(()),
            ExchangeResponseStatus::Err(e) => anyhow::bail!("schedule_cancel: {e}"),
        }
    }
}

/// Масштаб целей зеркала: paper-размеры считаются от бумажного эквити,
/// на бирже его нет — цели умножаются на real/paper, кап 1.0 (больше, чем
/// стратегия, не рискуем никогда). paper<=0 → 0 (нет базы — не торгуем).
/// Действует на обе сети при exec.scale_to_equity=true: иначе бумажные
/// размеры на маленьком счёте = плечо x20–x40 (инцидент 07.12).
fn equity_scale(paper_eq: trader_core::Decimal, real_eq: trader_core::Decimal) -> trader_core::Decimal {
    use trader_core::Decimal;
    if paper_eq <= Decimal::ZERO { return Decimal::ZERO; }
    (real_eq / paper_eq).clamp(Decimal::ZERO, Decimal::ONE)
}

/// Перевыставить ли триггер-стоп. Цена: гистерезис 0.2%. Размер: 5% —
/// грубо, но осознанно: equity-джиттер от плавающего PnL дёргал размер
/// цели каждый тик (scale = real/paper), и стоп снимал/перевыставлялся
/// 3 раза в минуту, заодно убивая висящий maker-вход (инцидент 07.12,
//  увиден на живом журнале после включения scale_to_equity). Стоп —
/// страховка от катастрофы, а не механизм выхода: точный выход делает
/// paper → зеркало дельтой. Недопокрытие до 5% на время между
/// перевыставлениями — приемлемая цена за тишину.
fn stop_needs_replace(old_stop: trader_core::Decimal, old_size: trader_core::Decimal,
                      stop: trader_core::Decimal, size: trader_core::Decimal) -> bool {
    use trader_core::Decimal;
    (old_stop - stop).abs() / stop > trader_core::dec(0.002)
        || (old_size - size).abs() > size * trader_core::dec(0.05)
}

/// ADL/ликвидация: позиция исчезла с биржи не по нашему ордеру. Срабатывает
/// ТОЛЬКО если позицию видели на бирже на прошлом тике (was_open) и есть наш
/// исполненный ордер. Новая цель, которую ещё не открывали, — НЕ ADL:
/// иначе детектор блокировал любой новый вход навсегда (инцидент 07.12:
/// paper держал лонги, тестнет стоял плоский с 15:08).
fn is_adl(was_open: bool, actual_flat: bool, has_filled_order: bool) -> bool {
    was_open && actual_flat && has_filled_order
}

/// Сервис исполнения: поднимается только при exec.enabled=true.
/// Без secrets.toml — понятная ошибка в журнал и «парковка» (не падает:
/// иначе супервизор перезапускал бы нас каждые 30с с новым error-событием;
/// владелец кладёт ключ и перезапускает систему).
pub async fn run(cfg: Config, store: Arc<Store>) {
    let e = cfg.exec.clone();
    if !e.enabled { return; }
    let net = if e.testnet { "testnet" } else { "MAINNET" };
    info!(net, "exec-сервис: старт");

    // Конфигурационные ошибки фатальны до вмешательства владельца → паркуемся.
    async fn park() -> ! {
        loop { tokio::time::sleep(Duration::from_secs(3600)).await; }
    }

    let raw = match std::fs::read_to_string(&e.secrets_path) {
        Ok(r) => r,
        Err(err) => {
            let _ = store.log_event("error", "exec",
                &format!("нет {}: {err}. Положи agent-ключ по docs/RUNBOOK-TESTNET.md", e.secrets_path));
            warn!("exec: нет secrets, сервис припаркован");
            park().await
        }
    };
    let secrets: Secrets = match toml::from_str(&raw) {
        Ok(s) => s,
        Err(err) => {
            let _ = store.log_event("error", "exec", &format!("битый secrets.toml: {err}"));
            park().await
        }
    };
    let venue = match HlVenue::connect(&secrets.hl_private_key, e.testnet).await {
        Ok(v) => v,
        Err(err) => {
            // сеть/недоступность — временно: выходим, супервизор перезапустит
            let _ = store.log_event("error", "exec", &format!("connect: {err:#}"));
            return;
        }
    };
    let _ = store.log_event("info", "exec",
        &format!("connected: {net}, dead man's switch {}с", e.dead_man_secs));

    // чистый старт без снятия страховки: немаркет-остатки прошлых сессий
    // снимаем, триггер-стопы оставляем и восстанавливаем в карту — рестарт
    // супервизора не должен оставлять позиции без стопов (DMS до $1M
    // оборота недоступен, страхуют только висящие триггеры). Если openOrders
    // не прочитался — ничего не снимаем: стопы важнее чистоты аккаунта.
    let mut stops: HashMap<String, (trader_core::Decimal, trader_core::Decimal)> = HashMap::new();
    match venue.recover_stops().await {
        Ok((n, recovered, cloids)) => {
            stops = recovered;
            for c in &cloids {
                let _ = store.set_order_status(c, "cancelled");
            }
            if n > 0 {
                let _ = store.log_event("info", "exec",
                    &format!("старт: снято {n} старых немаркет ордеров"));
            }
            if !stops.is_empty() {
                let _ = store.log_event("info", "exec",
                    &format!("старт: восстановлено {} триггер-стопов (рестарт не снимал страховку)",
                             stops.len()));
            }
        }
        Err(err) => {
            warn!(error = %err, "exec: recover_stops failed");
            let _ = store.log_event("warn", "exec",
                &format!("старт: openOrders не прочитан, старые ордера не трогаем — {err:#}"));
        }
    }

    let venue_name = if e.testnet { "hl_testnet" } else { "hl_mainnet" };
    // coin → (stop_px, size) выставленного стопа; на старте — восстановлено
    // из висящих триггеров (recover_stops выше)
    // coin → работающий maker-ордер (post-only); на старте пусто —
    // немаркет-остатки сняты, живых maker быть не должно
    let mut maker: HashMap<String, MakerEntry> = HashMap::new();
    // ADL/ликвидация: монеты, которые нельзя переоткрывать до ручного разбора.
    // Персистентно по venue (0020): рестарт НЕ снимает блок. Инцидент 07.12:
    // in-memory HashSet сбрасывался каждым рестартом → детектор спамил тем же
    // critical (8 повторов за час), а зеркало перевыставляло подавленную монету.
    let mut suppressed: HashSet<String> = store.adl_suppressed(venue_name)
        .unwrap_or_default();
    if !suppressed.is_empty() {
        let _ = store.log_event("info", "exec",
            &format!("старт: восстановлено ADL-подавление из БД: {} \
                     (блок не снимается рестартом; только paper закрыл цель или ручной разбор)",
                     suppressed.iter().cloned().collect::<Vec<_>>().join(", ")));
    }
    // нетто-позиции прошлого тика: ADL-детектору нужно «видели позицию на
    // бирже раньше», иначе любой новый вход — ложный ADL
    let mut prev_actual: HashMap<String, trader_core::Decimal> = HashMap::new();
    let mut last_heartbeat = 0i64;
    // HL открывает scheduleCancel только после $1M оборота аккаунта — на
    // свежем аккаунте heartbeat всегда ошибка. Не спамим: одна заметка в
    // журнал, повторная проверка порога раз в 30 мин.
    let mut dms_note_logged = false;
    let mut dms_retry_after = 0i64;

    loop {
        if e.mirror_paper {
            if let Err(err) = mirror_once(&venue, &store, &e, venue_name,
                                          &mut stops, &mut suppressed, &mut maker,
                                          &mut prev_actual).await {
                warn!(error = %err, "exec mirror tick failed");
                let _ = store.log_event("warn", "exec", &format!("mirror: {err:#}"));
            }
        }
        // пульс цикла: health меряет живость по heartbeats, не по событиям
        // (07.12: штатное равновесие без событий 17 минут давало ложный
        // «Exec молчит при открытых позициях»)
        let _ = store.heartbeat("exec");
        let now = trader_core::now_ts();
        if now - last_heartbeat >= 60 && now >= dms_retry_after {
            match venue.dead_man_heartbeat(e.dead_man_secs).await {
                Ok(()) => {
                    if dms_note_logged {
                        let _ = store.log_event("info", "exec",
                            "dead man's switch активирован: порог оборота пройден");
                        dms_note_logged = false;
                    }
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    if msg.contains("until enough volume traded") {
                        if !dms_note_logged {
                            let _ = store.log_event("info", "exec",
                                "dead man's switch недоступен: HL открывает scheduleCancel после $1M оборота аккаунта. До тех пор страховка — супервизор и триггер-стопы на бирже; порог проверяю раз в 30 мин");
                            dms_note_logged = true;
                        }
                        dms_retry_after = now + 1800;
                    } else {
                        warn!(error = %err, "dead man's switch heartbeat failed");
                        let _ = store.log_event("warn", "exec", &format!("heartbeat: {msg}"));
                    }
                }
            }
            last_heartbeat = now;
        }
        tokio::time::sleep(Duration::from_secs(e.poll_secs.max(5))).await;
    }
}

/// Резолюция работающих maker-ордеров. Post-only либо висит в стакане, либо
/// исполнился (полностью/частично) и исчез с книги. По cloid отличаем одно
/// от другого; исполнение считаем по сдвигу нетто-позиции монеты на бирже
/// (actual_before записан при постановке — openOrders размера фила не даёт).
/// Фил фиксируем в orders/fills: без этого запись висела «resting» навсегда,
/// ADL-детектор не видел позицию как открытую нами, а дедуп cloid блокировал
/// перевыставление до смены окна. Исчез без сдвига позиции = снят внешне.
async fn resolve_makers(
    venue: &HlVenue,
    store: &Store,
    maker: &mut HashMap<String, MakerEntry>,
    actual_map: &HashMap<String, trader_core::Decimal>,
    now: i64,
) -> Result<()> {
    // свежепоставленному ордеру даём пару секунд на появление в openOrders,
    // чтобы не принять его за исполненный из-за отстающего снапшота стакана
    let pending: Vec<String> = maker.iter()
        .filter(|(_, m)| now - m.placed_ts >= 5)
        .map(|(c, _)| c.clone()).collect();
    if pending.is_empty() { return Ok(()); }
    let open = venue.open_order_cloids().await?;
    for coin in pending {
        let Some(m) = maker.get(&coin).cloned() else { continue };
        let clhex = cloid_uuid("exec", &coin, m.delta, m.placed_ts / 300).to_string();
        if open.contains(&clhex) { continue; } // висит — ждём дальше
        let filled = actual_map.get(&coin).copied()
            .unwrap_or(trader_core::Decimal::ZERO) - m.actual_before;
        maker.remove(&coin);
        if filled.abs() > trader_core::Decimal::new(1, 9) {
            store.set_order_status(&clhex, "filled")?;
            if let Some(p) = store.latest_price(&coin).ok().flatten() {
                // цена/комиссия — оценка по mark; точные филы даст user_fills
                let szd = filled.abs();
                store.insert_fill(m.order_id, p, szd, p * szd * trader_core::dec(0.00015))?;
            }
            let _ = store.log_event("info", "exec",
                &format!("{coin}: maker исполнился Δ{filled:+.6} — фил зафиксирован"));
        } else {
            let _ = store.set_order_status(&clhex, "cancelled");
        }
    }
    Ok(())
}

/// Один цикл зеркала paper→биржа: цели из бумажных позиций, факт с биржи,
/// дельты рыночными ордерами (идемпотентно по cloid), триггер-стопы на бирже,
/// детектор ADL/ликвидации (позиция исчезла не по нашему ордеру).
async fn mirror_once(
    venue: &HlVenue,
    store: &Store,
    e: &trader_core::ExecConfig,
    venue_name: &str,
    stops: &mut HashMap<String, (trader_core::Decimal, trader_core::Decimal)>,
    suppressed: &mut HashSet<String>,
    maker: &mut HashMap<String, MakerEntry>,
    prev_actual: &mut HashMap<String, trader_core::Decimal>,
) -> Result<()> {
    use trader_core::Decimal;
    let positions = store.get_open_positions()?;
    // Цели масштабируем к реальному эквити venue (exec.scale_to_equity):
    // бумага со временем уходит от $1000 старта, кран даёт 999 USDC — без
    // сайзинга плечо ползёт в x20–x40: маржин-отказы, частичные филы,
    // ликвидационный шум (инцидент 07.12). Репетируем тот режим, что
    // пойдёт на реал: плечо paper ≈ 2x.
    // Decimal на всём пути (AGENTS; f64 здесь до 07.12 — закрыто).
    let scale = if e.scale_to_equity {
        let paper_eq = store.equity_at_or_before(trader_core::now_ts())?
            .unwrap_or(Decimal::ZERO);
        let real_eq = venue.account_equity().await?;
        equity_scale(paper_eq, real_eq)
    } else {
        Decimal::ONE
    };
    let targets: Vec<(String, Decimal)> = positions.iter()
        .map(|p| (p.coin.clone(), signed_size(&p.side, p.size_btc) * scale))
        .collect();
    let actual = venue.exchange_positions().await?;
    let px = |c: &str| store.latest_price(c).ok().flatten();
    let now = trader_core::now_ts();

    let mut target_map: HashMap<String, Decimal> = HashMap::new();
    for (c, s) in &targets { *target_map.entry(c.clone()).or_default() += s; }
    let actual_map: HashMap<String, Decimal> = actual.iter().cloned().collect();

    // судьба maker-ордеров: post-only либо висит, либо исполнился (полностью
    // или частично) и исчез с книги. Фиксируем фил по сдвигу actual — иначе
    // он оставался «resting» в БД навсегда: ADL-детектор был слеп к таким
    // позициям, а фантомная запись блокировала перевыставление тем же
    // cloid до смены 5-минутного окна (ревью 07.12).
    resolve_makers(venue, store, maker, &actual_map, now).await?;

    // ADL/ликвидация: бумажная позиция открыта, мы её выставляли на биржу
    // (есть filled-ордер), а на бирже плоско — закрыл кто-то другой.
    for (coin, t) in &target_map {
        if t.abs() < Decimal::new(1, 10) || suppressed.contains(coin) { continue; }
        let a = actual_map.get(coin).copied().unwrap_or(Decimal::ZERO);
        let was_open = prev_actual.get(coin)
            .map(|p| p.abs() >= Decimal::new(1, 10)).unwrap_or(false);
        if is_adl(was_open, a.abs() < Decimal::new(1, 10),
                  store.has_filled_exec_order(coin)?) {
            suppressed.insert(coin.clone());
            // персистентно: рестарт не должен снимать запрет переоткрытия
            let _ = store.set_adl_suppressed(venue_name, coin);
            let _ = store.log_event("critical", "exec",
                &format!("{coin}: позиция исчезла с биржи не по нашему ордеру \
                          (ADL/ликвидация?) — переоткрытие запрещено до ручного разбора"));
        }
    }
    // paper сам закрыл позицию → подавление снимается (в памяти и в БД)
    let released: Vec<String> = suppressed.iter()
        .filter(|c| target_map.get(*c).map(|t| t.abs() <= Decimal::new(1, 10)).unwrap_or(true))
        .cloned().collect();
    suppressed.retain(|c| target_map.get(c).map(|t| t.abs() > Decimal::new(1, 10)).unwrap_or(false));
    for c in released {
        let _ = store.clear_adl_suppressed(venue_name, &c);
    }

    // ребаланс дельтами. Maker-first: post-only лимит на 5бпс лучше референса;
    // не исполнился за maker_fallback_secs → снять и уйти в рынок (cloid
    // другого тега, чтобы дедуп по maker-записи не блокировал фолбэк).
    let eff_targets: Vec<(String, Decimal)> = targets.iter()
        .filter(|(c, _)| !suppressed.contains(c)).cloned().collect();
    let plan = plan_rebalance(&eff_targets, &actual, trader_core::dec(e.min_delta_usd), px);
    let planned: HashSet<String> = plan.iter().map(|(c, _)| c.clone()).collect();
    // цель достигнута/исчезла, а maker-ордер висит → снять (поздний fill
    // создал бы позицию, которой в paper уже нет)
    for coin in maker.keys().cloned().collect::<Vec<_>>() {
        if !planned.contains(&coin) {
            let m = maker.get(&coin).expect("ключ из keys");
            let clhex = cloid_uuid("exec", &coin, m.delta, m.placed_ts / 300).to_string();
            let _ = venue.cancel_coin_orders(&coin).await;
            // статус «cancelled», а не молчаливый «resting»: иначе фантом
            // блокировал бы перевыставление тем же cloid до смены окна
            let _ = store.set_order_status(&clhex, "cancelled");
            maker.remove(&coin);
            stops.remove(&coin); // снятие общих ордеров монеты убило и стоп — перевыставим
        }
    }
    for (coin, delta) in plan {
        let window = now / 300; // окно 5 мин против дублей
        let cl = cloid_uuid("exec", &coin, delta, window);
        let clhex = cl.to_string();
        let sz = venue.round_sz(&coin, delta.abs());
        if sz <= Decimal::ZERO { continue; }
        let side = if delta > Decimal::ZERO { "buy" } else { "sell" };

        if e.maker_first {
            match maker.get(&coin) {
                Some(m) if now - m.placed_ts < e.maker_fallback_secs as i64 => {
                    continue; // maker-ордер работает, ждём
                }
                Some(m) => {
                    let clhex = cloid_uuid("exec", &coin, m.delta, m.placed_ts / 300).to_string();
                    let _ = venue.cancel_coin_orders(&coin).await;
                    let _ = store.set_order_status(&clhex, "cancelled");
                    maker.remove(&coin);
                    stops.remove(&coin); // тот же cancel убил и стоп — перевыставим
                    let _ = store.log_event("info", "exec",
                        &format!("{coin}: maker не исполнился за {}с — фолбэк в рынок",
                                 e.maker_fallback_secs));
                }
                None => {
                    if blocks_resend(store.order_status(&clhex)?.as_deref()) { continue; }
                    let ref_px = px(&coin).unwrap_or(Decimal::ZERO);
                    match venue.maker_delta(&coin, delta, ref_px, cl).await {
                        Ok(p) => {
                            let intent = store.insert_exec_intent("exec_rebalance",
                                &format!("maker {coin}: Δ{delta:+.6} @ {p} ({venue_name})"),
                                "approved")?;
                            let order_id = store.insert_order(intent, &clhex, venue_name, side,
                                sz, "resting")?;
                            maker.insert(coin.clone(), MakerEntry {
                                placed_ts: now, delta,
                                actual_before: actual_map.get(&coin).copied().unwrap_or(Decimal::ZERO),
                                order_id,
                            });
                            let _ = store.log_event("info", "exec",
                                &format!("{coin}: maker-лимит {side} {sz} @ {p}"));
                            continue;
                        }
                        Err(err) => {
                            // post-only отклонён (пересёк бы стакан) → сразу рынок
                            let _ = store.log_event("warn", "exec",
                                &format!("{coin}: maker отклонён ({err:#}) — сразу в рынок"));
                        }
                    }
                }
            }
        }

        // рыночный путь: maker_first=false, таймаут или отказ post-only
        let clf = cloid_uuid("exec-mkt", &coin, delta, window);
        let clfhex = clf.to_string();
        if blocks_resend(store.order_status(&clfhex)?.as_deref()) { continue; }
        let intent = store.insert_exec_intent("exec_rebalance",
            &format!("зеркало {coin}: Δ{delta:+.6} рынком ({venue_name})"), "approved")?;
        let oid = store.insert_order(intent, &clfhex, venue_name, side, sz, "sent")?;
        match venue.market_delta(&coin, delta, clf).await {
            Ok(fact) => {
                store.set_order_status(&clfhex, "filled")?;
                // факт с биржи (totalSz/avgPx из Filled); fallback — плановый
                // размер по mark, как раньше. Частичный фил IOC на тонком
                // стакане тестнета теперь виден в БД сразу, не по косвенным
                // признакам (07.12: бухгалтерия врала на 40–45%).
                let (fsz, fpx) = fact.unwrap_or_else(|| {
                    let p = store.latest_price(&coin).ok().flatten()
                        .unwrap_or_else(|| trader_core::dec(0.0));
                    (sz, p)
                });
                store.insert_fill(oid, fpx, fsz,
                    fpx * fsz * trader_core::dec(0.00045))?;
                if (fsz - sz).abs() > Decimal::new(1, 10) {
                    let _ = store.log_event("warn", "exec",
                        &format!("{coin}: IOC частичный фил {fsz} из {sz} @ {fpx} \
                                 — остаток доедит по свежему actual"));
                }
                info!(coin, delta = %delta, "exec: ребаланс исполнен");
                let _ = store.log_event("info", "exec",
                    &format!("{coin}: Δ{delta:+.6} исполнено ({side} {fsz} @ {fpx})"));
            }
            Err(err) => {
                store.set_order_status(&clfhex, "rejected")?;
                warn!(coin, error = %err, "exec: ордер отклонён");
                let _ = store.log_event("warn", "exec",
                    &format!("{coin}: ордер отклонён — {err:#}"));
            }
        }
    }

    // стопы на бирже: один триггер на нетто-позицию монеты у ближайшего
    // к цене paper-стопа (консервативно для агрегата). Трейлинг paper
    // двигает stop_price → перевыставляем при сдвиге > 0.2%.
    let mut want: HashMap<String, (bool, Decimal, Decimal)> = HashMap::new();
    for (coin, t) in &target_map {
        if t.abs() < Decimal::new(1, 10) || suppressed.contains(coin) { continue; }
        let is_long = *t > Decimal::ZERO;
        let mut best: Option<Decimal> = None;
        for p in positions.iter().filter(|p| p.coin == *coin && (p.side == "long") == is_long) {
            let sp = p.stop_price;
            best = Some(match best {
                None => sp,
                Some(b) => if is_long { b.max(sp) } else { b.min(sp) },
            });
        }
        if let Some(stop) = best { want.insert(coin.clone(), (is_long, t.abs(), stop)); }
    }
    for coin in stops.keys().cloned().collect::<Vec<_>>() {
        if !want.contains_key(&coin) {
            // 07.12 ревью: раньше только забывали карту — триггер-сирота на
            // бирже мог сработать по НОВОЙ позиции той же монеты. Отменяем
            // ордер на бирже, карты инвалидируем (отмена коснётся и maker).
            let _ = venue.cancel_coin_orders(&coin).await;
            stops.remove(&coin);
            maker.remove(&coin);
        }
    }
    for (coin, (is_long, size, stop)) in want {
        let need = match stops.get(&coin) {
            None => true,
            Some((old_stop, old_size)) => stop_needs_replace(*old_stop, *old_size, stop, size),
        };
        if !need { continue; }
        // старый стоп этой монеты снимаем (висящие ордера на выделенном
        // аккаунте — только наши стопы; входы рыночные, не резидентные).
        // maker-вход тоже снят → следующий тик выставит заново, не ждём
        // таймаут зря.
        let _ = venue.cancel_coin_orders(&coin).await;
        maker.remove(&coin);
        let cl = cloid_uuid("stop", &coin, stop, trader_core::now_ts() / 300);
        match venue.place_stop(&coin, is_long, size, stop, cl).await {
            Ok(()) => {
                stops.insert(coin.clone(), (stop, size));
                let _ = store.log_event("info", "exec",
                    &format!("{coin}: стоп-триггер @ {stop:.2} (size {size:.6})"));
            }
            Err(err) => {
                stops.remove(&coin);
                let _ = store.log_event("warn", "exec",
                    &format!("{coin}: стоп не встал — {err:#}"));
            }
        }
    }

    // снимок нетто-позиций для ADL-детектора следующего тика: was_open
    // определяется по нему — новая цель без истории на бирже не ADL
    *prev_actual = actual_map;
    Ok(())
}

#[cfg(test)]
mod tests {    use super::*;
    use trader_core::{dec, Decimal};

    fn px(_: &str) -> Option<Decimal> { Some(dec(50000.0)) }

    #[test]
    fn scale_targets_by_real_equity() {
        // mainnet: $105 реальных против $10k бумажных → ~1%
        let s = equity_scale(dec(10041.0), dec(105.26));
        assert!((s - dec(0.01048)).abs() < dec(0.0001));
        // кап 1.0: реальный счёт больше бумаги — не увеличиваемся
        assert_eq!(equity_scale(dec(10041.0), dec(20000.0)), Decimal::ONE);
        assert_eq!(equity_scale(Decimal::ZERO, dec(105.26)), Decimal::ZERO);
        assert_eq!(equity_scale(dec(10041.0), Decimal::ZERO), Decimal::ZERO);
        // тестнет с краном 999 против бумажных $11k → ~9% (плечо ~2x,
        // а не x20–x40 «как есть» — инцидент 07.12)
        let s = equity_scale(dec(11234.0), dec(999.0));
        assert!((s - dec(0.0889)).abs() < dec(0.001));
    }

    #[test]
    fn stop_replace_hysteresis_absorbs_equity_jitter() {
        use trader_core::dec;
        // цена сдвинулась на 0.1% — не трогаем (гистерезис 0.2%)
        assert!(!stop_needs_replace(dec(47111.0), dec(0.0510), dec(47150.0), dec(0.0510)));
        // цена сдвинулась на 0.5% — перевыставляем
        assert!(stop_needs_replace(dec(47111.0), dec(0.0510), dec(47350.0), dec(0.0510)));
        // размер цели задржал от джиттера equity на 3% — НЕ трогаем
        // (07.12: порог 1e-10 дёргал стоп и убивал maker каждый тик)
        assert!(!stop_needs_replace(dec(47111.0), dec(0.0510), dec(47111.0), dec(0.0526)));
        // размер реально изменился на 8% — перевыставляем
        assert!(stop_needs_replace(dec(47111.0), dec(0.0510), dec(47111.0), dec(0.0552)));
        // новый стоп — всегда ставим (старого нет, триггер по цене сработает
        // на любом отличии старой цены от новой)
        assert!(stop_needs_replace(dec(0.0), dec(0.0), dec(47111.0), dec(0.0510)));
    }

    #[test]
    fn statuses_error_is_not_success() {
        // Инцидент 07.12: IOC на тонком стакане тестнета вернул Ok+Error,
        // мы считали это fill'ом и гоняли дельту по кругу (churn + комиссии).
        let err: ExchangeResponse = serde_json::from_value(serde_json::json!({
            "type": "order", "data": {"statuses": [{"error": "Order could not immediately match"}]}
        })).unwrap();
        assert!(check_statuses(&err).is_err());
        let ok: ExchangeResponse = serde_json::from_value(serde_json::json!({
            "type": "order", "data": {"statuses": [{"filled": {"totalSz": "0.01", "avgPx": "100.0", "oid": 1}}]}
        })).unwrap();
        assert!(check_statuses(&ok).is_ok());
    }

    #[test]
    fn statuses_filled_returns_actual_fact() {
        // Факт исполнения (totalSz/avgPx) — для честной бухгалтерии при
        // частичном IOC-филе на тонком стакане (07.12: план 0.46, факт 0.25).
        let ok: ExchangeResponse = serde_json::from_value(serde_json::json!({
            "type": "order", "data": {"statuses": [{"filled": {"totalSz": "0.24972", "avgPx": "47168.5", "oid": 1}}]}
        })).unwrap();
        let (sz, px) = check_statuses(&ok).unwrap().expect("filled с фактом");
        assert_eq!(sz, dec(0.24972));
        assert_eq!(px, dec(47168.5));
        // Filled не пришёл — None, не падаем
        let bare: ExchangeResponse = serde_json::from_value(serde_json::json!({
            "type": "order", "data": {"statuses": [{"resting": {"oid": 2}}]}
        })).unwrap();
        assert!(check_statuses(&bare).unwrap().is_none());
    }

    #[test]
    fn round_px_hl_rules() {
        // BTC (sz_dec=3 → ≤3 десятичных): 5 значащих цифр
        assert_eq!(round_px_rules(3, dec(48088.4567)), dec(48088.0));
        // мелкая цена: сначала 5 значащих, потом кап десятичных
        assert_eq!(round_px_rules(3, dec(0.01234567)), dec(0.012));
        // ETH (sz_dec=2 → ≤4 десятичных): 1479.75678 → 5 значащих = 1479.8
        assert_eq!(round_px_rules(2, dec(1479.75678)), dec(1479.8));
        assert_eq!(round_px_rules(3, Decimal::ZERO), Decimal::ZERO);
        // инцидент 07.12: стоп BTC 48277.54 и лимит 53105.294 отклонялись
        // «Order has invalid price» — теперь округляются под правила HL
        assert_eq!(round_px_rules(3, dec(48277.54)), dec(48278.0));
        assert_eq!(round_px_rules(3, dec(53105.294)), dec(53105.0));
    }

    #[test]
    fn cloid_deterministic_and_unique() {
        // одинаковые входы → одинаковый cloid (идемпотентность повторов)
        assert_eq!(cloid_uuid("exec", "BTC", dec(0.01), 100), cloid_uuid("exec", "BTC", dec(0.01), 100));
        // любое отличие → другой cloid
        assert_ne!(cloid_uuid("exec", "BTC", dec(0.01), 100), cloid_uuid("exec", "BTC", dec(0.02), 100));
        assert_ne!(cloid_uuid("exec", "BTC", dec(0.01), 100), cloid_uuid("exec", "BTC", dec(0.01), 101));
        assert_ne!(cloid_uuid("exec", "BTC", dec(0.01), 100), cloid_uuid("stop", "BTC", dec(0.01), 100));
        assert_ne!(cloid_uuid("exec", "BTC", dec(0.01), 100), cloid_uuid("exec", "ETH", dec(0.01), 100));
    }

    #[test]
    fn signed() {
        assert_eq!(signed_size("long", dec(0.01)), dec(0.01));
        assert_eq!(signed_size("short", dec(0.01)), dec(-0.01));
    }

    #[test]
    fn rebalance_aggregates_multi_positions() {
        // paper: два шорта BTC (HL неттит) → цель −0.03; на бирже пусто
        let targets = vec![("BTC".to_string(), dec(-0.01)), ("BTC".to_string(), dec(-0.02))];
        let plan = plan_rebalance(&targets, &[], dec(10.0), px);
        assert_eq!(plan, vec![("BTC".to_string(), dec(-0.03))]);
    }

    #[test]
    fn rebalance_closes_orphan_exchange_position() {
        // на бирже лонг ETH, в paper цели нет → закрыть (−0.5)
        let actual = vec![("ETH".to_string(), dec(0.5))];
        let plan = plan_rebalance(&[], &actual, dec(10.0), |_| Some(dec(3000.0)));
        assert_eq!(plan, vec![("ETH".to_string(), dec(-0.5))]);
    }

    #[test]
    fn rebalance_ignores_dust_and_matched() {
        // цель совпадает с фактом → пусто; дельта на $5 < min $10 → пусто
        let targets = vec![("BTC".to_string(), dec(0.01))];
        let actual = vec![("BTC".to_string(), dec(0.01))];
        assert!(plan_rebalance(&targets, &actual, dec(10.0), px).is_empty());
        let actual2 = vec![("BTC".to_string(), dec(0.0099))]; // дельта 0.0001×50000 = $5
        assert!(plan_rebalance(&targets, &actual2, dec(10.0), px).is_empty());
        // без цены — не трогаем (нет данных для оценки дельты)
        assert!(plan_rebalance(&targets, &[], dec(10.0), |_| None).is_empty());
    }

    #[test]
    fn dedup_blocks_live_not_cancelled() {
        // Ревью 07.12: «cancelled» (сняли сами, ордера на бирже нет) не должен
        // блокировать повтор — иначе фантомная запись держала бы дельту без
        // ордера до смены 5-минутного окна. «Живые» и исполненные блокируют.
        assert!(!blocks_resend(None));
        assert!(!blocks_resend(Some("cancelled")));
        assert!(blocks_resend(Some("resting")));
        assert!(blocks_resend(Some("sent")));
        assert!(blocks_resend(Some("filled")));
        // «rejected» блокирует осознанно: постоянная ошибка тонкого стакана
        // тестнета превратила бы повторы в churn (инцидент 07.12)
        assert!(blocks_resend(Some("rejected")));
    }

    #[test]
    fn norm_cloid_hl_format() {
        // HL отдаёт cloid как "0x"+hex без дефисов; в БД — uuid с дефисами
        let cl = cloid_uuid("exec", "BTC", dec(0.01), 100);
        let raw = format!("0x{}", cl.simple());
        assert_eq!(norm_cloid(&raw).as_deref(), Some(cl.to_string()).as_deref());
        assert_eq!(norm_cloid(&cl.to_string()).as_deref(), Some(cl.to_string()).as_deref());
        assert!(norm_cloid("zz").is_none());
    }

    #[test]
    fn split_open_orders_keeps_stops_cancels_limits() {
        // Рестарт (инцидент 07.12): снимаем только «обычные» лимитки (остатки
        // maker-входов), триггер-стопы и неизвестные типы не трогаем.
        let orders = serde_json::json!([
            {"coin": "BTC", "oid": 1, "orderType": "Limit", "limitPx": "48000.0", "sz": "0.01"},
            {"coin": "ETH", "oid": 2, "orderType": "Stop Market", "triggerPx": "3000.0",
             "sz": "0.5", "reduceOnly": true},
            {"coin": "SOL", "oid": 3, "orderType": "Take Profit Limit",
             "triggerPx": "210.0", "sz": "2.0"},
            {"coin": "XRP", "oid": 4, "orderType": "SomethingNew", "sz": "1.0"}
        ]);
        let (cancel, stops) = split_open_orders(orders.as_array().unwrap());
        assert_eq!(cancel, vec![("BTC".to_string(), 1u64)]);
        assert_eq!(stops, vec![("ETH".to_string(), dec(3000.0), dec(0.5)),
                               ("SOL".to_string(), dec(210.0), dec(2.0))]);
        // ensure-stop читает только свою монету и не путает лимиты со стопами.
        let eth = stop_order_rows(orders.as_array().unwrap(), "ETH");
        assert_eq!(eth, vec![(2, dec(3000.0), dec(0.5))]);
        assert!(stop_order_rows(orders.as_array().unwrap(), "BTC").is_empty());
        assert!(is_missing_order_text("Order not found"));
        assert!(!is_missing_order_text("connection timed out"));
    }

    #[test]
    fn maker_cloid_stable_within_window() {
        // Постановка в начале окна, резолюция в конце — cloid тот же,
        // иначе резолюция не найдёт ордер в БД; через границу окна — другой.
        // Граница окна = placed_ts/300, берём w кратно 300.
        let w = 999_900; // 3333 * 300
        let placed = cloid_uuid("exec", "BTC", dec(0.01), w / 300);
        let later = cloid_uuid("exec", "BTC", dec(0.01), (w + 299) / 300);
        assert_eq!(placed, later);
        let next_window = cloid_uuid("exec", "BTC", dec(0.01), (w + 300) / 300);
        assert_ne!(placed, next_window);
    }

    #[test]
    fn adl_only_when_position_was_seen_open() {
        // Инцидент 07.12: новая цель (paper лонг) + плоская биржа + старые
        // филы = ложный ADL, зеркало вставало навсегда. Теперь нужен was_open.
        assert!(!is_adl(false, true, true), "новая цель до первого фила — НЕ ADL");
        assert!(is_adl(true, true, true), "видели на бирже, исчезла, есть фил — ADL");
        assert!(!is_adl(true, false, true), "позиция на месте — не ADL");
        assert!(!is_adl(true, true, false), "нет нашего фила — не ADL");
    }
}
