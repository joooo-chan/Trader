//! trader-core: общие типы, конфиг, утилиты. Ни один крейт не тащит лишнего.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    Rss,
    Fng,
    /// Официальные анонсы Binance (листинги и пр.) через публичный cms API.
    Binance,
    /// Агрегатор CryptoCompare (CoinDesk Data): JSON API, нужен бесплатный
    /// ключ — подставляется прямо в url конфига (trader.toml вне git).
    Cryptocompare,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SourceConfig {
    pub id: String,
    pub kind: SourceKind,
    pub url: String,
    pub interval_secs: u64,
    pub lang: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    /// Каталог данных (SQLite и пр.). Относительный — от cwd процесса.
    pub data_dir: PathBuf,
    #[serde(default = "default_web_addr")]
    pub web_addr: String,
    #[serde(default)]
    pub llm: LlmConfig,
    #[serde(default)]
    pub market: MarketConfig,
    #[serde(default)]
    pub paper: PaperConfig,
    #[serde(default)]
    pub exec: ExecConfig,
    pub sources: Vec<SourceConfig>,
}

/// Исполнение на Hyperliquid (этап 3: тестнет). По умолчанию выключено;
/// ключ — только из config/secrets.toml (в git не попадает).
#[derive(Debug, Clone, Deserialize)]
pub struct ExecConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub testnet: bool,
    #[serde(default = "default_secrets_path")]
    pub secrets_path: String,
    /// Dead man's switch: scheduleCancel на now+dead_man_secs, heartbeat 60с.
    /// Если бот умер — биржа сама отменит открытые ордера.
    #[serde(default = "default_dead_man")]
    pub dead_man_secs: u64,
    /// Зеркало paper→биржа: повторять бумажные позиции ордерами (этап 3).
    #[serde(default = "default_true")]
    pub mirror_paper: bool,
    /// Период цикла зеркала/сверки, сек.
    #[serde(default = "default_exec_poll")]
    pub poll_secs: u64,
    /// Минимальная дельта ребаланса в $ (мин. нотионал HL ~$10; пыль не гоняем).
    #[serde(default = "default_min_delta")]
    pub min_delta_usd: f64,
    /// Maker-first: входы/выходы зеркала post-only лимитами (0.015% maker
    /// вместо 0.045% taker + проскальзывание); фолбэк в рынок по таймауту.
    #[serde(default = "default_true")]
    pub maker_first: bool,
    /// Сколько секунд maker-ордер ждёт исполнения до фолбэка в рынок.
    #[serde(default = "default_maker_fallback")]
    pub maker_fallback_secs: u64,
    /// Масштабировать цели зеркала к реальному эквити venue (real/paper,
    /// кап 1.0). На мейннете — обязательно ($105 против бумажных $10k,
    /// иначе плечо x100). На тестнете — тоже включаем: бумага со временем
    /// уходит от $1000 старта, а кран даёт 999 USDC, без сайзинга плечо
    /// ползёт в x20–x40: маржин-отказы, частичные филы, ликвидационный шум
    /// (инцидент 07.12). Репетируем на тестнете тот же режим, что пойдёт
    /// на реал: плечо paper ≈ 2x.
    #[serde(default = "default_true")]
    pub scale_to_equity: bool,
}

impl Default for ExecConfig {
    fn default() -> Self {
        Self { enabled: false, testnet: true, secrets_path: default_secrets_path(),
               dead_man_secs: default_dead_man(), mirror_paper: true,
               poll_secs: default_exec_poll(), min_delta_usd: default_min_delta(),
               maker_first: true, maker_fallback_secs: default_maker_fallback(),
               scale_to_equity: true }
    }
}

fn default_true() -> bool { true }
fn default_secrets_path() -> String { "config/secrets.toml".to_string() }
fn default_dead_man() -> u64 { 300 }
fn default_exec_poll() -> u64 { 15 }
fn default_min_delta() -> f64 { 11.0 }
fn default_maker_fallback() -> u64 { 45 }

#[derive(Debug, Clone, Deserialize)]
pub struct MarketConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_market_interval")]
    pub interval_secs: u64,
    #[serde(default = "default_coins")]
    pub coins: Vec<String>,
    /// Площадка фида: false (default) — мейннет, true — тестнет. Должна
    /// совпадать с exec.testnet: paper считает стопы/TP/трейлинг по этим
    /// ценам, зеркало исполняет на той же площадке. Рассинхрон = слепота
    /// paper к реальным ценам исполнения (инцидент 07.12: TP на тестнете
    /// пройден, а paper по мейннет-фиду его не видел).
    #[serde(default)]
    pub testnet: bool,
}

impl Default for MarketConfig {
    fn default() -> Self {
        Self { enabled: false, interval_secs: default_market_interval(),
               coins: default_coins(), testnet: false }
    }
}

fn default_market_interval() -> u64 { 30 }
fn default_coins() -> Vec<String> { vec!["BTC".into(), "ETH".into(), "SOL".into()] }

/// Бумажная торговля (этап 2). Лимиты — из риск-спеки (SPECS §5).
#[derive(Debug, Clone, Deserialize)]
pub struct PaperConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_start_equity")]
    pub start_equity: f64,
    #[serde(default = "default_risk_pct")]
    pub risk_pct: f64,
    #[serde(default = "default_stop_pct")]
    pub stop_pct: f64,
    #[serde(default = "default_rr")]
    pub rr: f64,
    #[serde(default = "default_min_conf")]
    pub min_confidence: f64,
    #[serde(default = "default_max_age")]
    pub max_signal_age_secs: i64,
    /// Множитель ATR(14) 1h для дистанции стопа. Если индикаторы
    /// недоступны/устарели — fallback на stop_pct.
    #[serde(default = "default_atr_mult")]
    pub atr_mult: f64,
    /// EMA-фильтр тренда: периоды на 1h-свечах.
    #[serde(default = "default_ema_fast")]
    pub ema_fast: u32,
    #[serde(default = "default_ema_slow")]
    pub ema_slow: u32,
    /// Тренд-фильтр вкл/выкл. false = контртрендовые входы разрешены
    /// (бумажный эксперимент: лонг-отскоки в даунтренде и т.п.).
    /// На реальные деньги — только true.
    #[serde(default = "default_trend_filter")]
    pub trend_filter: bool,
    /// Veto входа, если |funding| выше порога (часовая ставка HL, 0.0005 = 0,05%/ч).
    #[serde(default = "default_funding_veto")]
    pub funding_veto: f64,
    /// Максимум одновременных позиций по портфелю.
    #[serde(default = "default_max_positions")]
    pub max_positions: usize,
    /// Максимум одновременных позиций на одну монету (пирамида ограничена).
    #[serde(default = "default_max_per_coin")]
    pub max_per_coin: usize,
    /// Трейлинг-стоп активируется после профита в N×R (R = стартовая дистанция стопа).
    /// Дальше стоп = пик ± R; только ужесточается. На активации = безубыток.
    #[serde(default = "default_trail_activate_r")]
    pub trail_activate_r: f64,
    /// Дневной стоп-предел: падение эквити за 24ч больше N% → новые входы запрещены.
    #[serde(default = "default_daily_loss_limit")]
    pub daily_loss_limit_pct: f64,
    /// Задержка входа после новости, сек: первые минуты — зона HFT и худшего
    /// спреда; наша жила — post-news дрейф (наработки/05 §2).
    #[serde(default = "default_entry_delay")]
    pub entry_delay_secs: i64,
    /// Лимит новых позиций за сутки (защита от переторговки, урок Gemini).
    #[serde(default = "default_max_trades_day")]
    pub max_trades_per_day: i64,
    /// Модель проскальзывания на сторону, базисные пункты (честная бумага).
    #[serde(default = "default_slippage_bps")]
    pub slippage_bps: f64,
    /// Адаптивные режимы (defensive/normal/aggressive) от эквити и серии побед.
    #[serde(default = "default_adaptive")]
    pub adaptive: bool,
    /// Комиссионный гейт (SPECS §5): вход только если ожидаемый ход до TP
    /// больше N× полных издержек круга (комиссии + проскальзывание + funding
    /// за ожидаемое время удержания). 0 = гейт выключен.
    #[serde(default = "default_cost_gate_mult")]
    pub cost_gate_mult: f64,
    /// Подтверждение объёмом (SPECS §4): сигнал без всплеска объёма 1ч
    /// (к медиане 24ч ≥ порога) получает −confirm_penalty к confidence.
    /// 0 = фильтр выключен.
    #[serde(default = "default_confirm_vol_spike")]
    pub confirm_vol_spike: f64,
    #[serde(default = "default_confirm_penalty")]
    pub confirm_penalty: f64,
    /// Подтверждение открытым интересом (SPECS §4): |изменение OI за ~1ч|
    /// больше порога засчитывается как подтверждение наравне с объёмом.
    #[serde(default = "default_confirm_oi_chg")]
    pub confirm_oi_chg: f64,
    /// F&G-модулятор сайзинга (SPECS §4): extreme fear (≤N) + шорт или
    /// extreme greed (≥100−N) + лонг → размер × fng_size_mult (толпа уже
    /// в такой позиции). 0 = выключен.
    #[serde(default = "default_fng_extreme")]
    pub fng_extreme: i64,
    #[serde(default = "default_fng_size_mult")]
    pub fng_size_mult: f64,
    /// Лимитный вход у отката (maker-first): вместо рынка по mark — лимит
    /// на pullback_bps лучше цены с TTL entry_ttl_secs; не исполнился —
    /// вход отменяется. false = рыночный вход как раньше.
    #[serde(default = "default_entry_limit")]
    pub entry_limit: bool,
    #[serde(default = "default_pullback_bps")]
    pub pullback_bps: f64,
    #[serde(default = "default_entry_ttl")]
    pub entry_ttl_secs: i64,
    /// Fallback при истёкшем лимите: если цена ушла против входа не больше
    /// 0.25R (дрейф жив) — входим по рынку; дальше — погоня, пропуск.
    /// Без него лимитные входы систематически пропускают сильные тренды.
    #[serde(default = "default_entry_fallback")]
    pub entry_fallback_market: bool,
    /// Куда исполняются решения движка (ADR-0008): "sqlite" (песочница,
    /// default) — виртуальный портфель в SQLite; "venue" — прямая торговля
    /// на площадке: ордера вместо бумажных филов, эквити из user_state,
    /// стопы-триггеры на бирже, зеркало (exec.mirror_paper) обязано быть
    /// выключено — иначе paper паркуется с критической ошибкой.
    #[serde(default = "default_portfolio_backend")]
    pub portfolio_backend: String,
}

impl Default for PaperConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            start_equity: default_start_equity(),
            risk_pct: default_risk_pct(),
            stop_pct: default_stop_pct(),
            rr: default_rr(),
            min_confidence: default_min_conf(),
            max_signal_age_secs: default_max_age(),
            atr_mult: default_atr_mult(),
            ema_fast: default_ema_fast(),
            ema_slow: default_ema_slow(),
            trend_filter: default_trend_filter(),
            funding_veto: default_funding_veto(),
            max_positions: default_max_positions(),
            max_per_coin: default_max_per_coin(),
            trail_activate_r: default_trail_activate_r(),
            daily_loss_limit_pct: default_daily_loss_limit(),
            entry_delay_secs: default_entry_delay(),
            max_trades_per_day: default_max_trades_day(),
            slippage_bps: default_slippage_bps(),
            adaptive: default_adaptive(),
            cost_gate_mult: default_cost_gate_mult(),
            confirm_vol_spike: default_confirm_vol_spike(),
            confirm_penalty: default_confirm_penalty(),
            confirm_oi_chg: default_confirm_oi_chg(),
            fng_extreme: default_fng_extreme(),
            fng_size_mult: default_fng_size_mult(),
            entry_limit: default_entry_limit(),
            pullback_bps: default_pullback_bps(),
            entry_ttl_secs: default_entry_ttl(),
            entry_fallback_market: default_entry_fallback(),
            portfolio_backend: default_portfolio_backend(),
        }
    }
}

fn default_start_equity() -> f64 { 100.0 }
fn default_risk_pct() -> f64 { 2.0 }
fn default_stop_pct() -> f64 { 3.0 }
fn default_rr() -> f64 { 1.5 }
fn default_min_conf() -> f64 { 0.6 }
fn default_max_age() -> i64 { 7200 }
fn default_atr_mult() -> f64 { 1.5 }
fn default_ema_fast() -> u32 { 50 }
fn default_ema_slow() -> u32 { 200 }
fn default_trend_filter() -> bool { true }
fn default_funding_veto() -> f64 { 0.0005 }
fn default_max_positions() -> usize { 5 }
fn default_max_per_coin() -> usize { 2 }
fn default_trail_activate_r() -> f64 { 1.0 }
fn default_daily_loss_limit() -> f64 { 10.0 }
fn default_entry_delay() -> i64 { 300 }
fn default_max_trades_day() -> i64 { 10 }
fn default_slippage_bps() -> f64 { 2.0 }
fn default_adaptive() -> bool { true }
fn default_cost_gate_mult() -> f64 { 3.0 }
fn default_confirm_vol_spike() -> f64 { 1.5 }
fn default_confirm_penalty() -> f64 { 0.1 }
fn default_confirm_oi_chg() -> f64 { 0.02 }
fn default_fng_extreme() -> i64 { 10 }
fn default_fng_size_mult() -> f64 { 0.5 }
fn default_entry_limit() -> bool { true }
fn default_pullback_bps() -> f64 { 20.0 }
fn default_entry_ttl() -> i64 { 600 }
fn default_entry_fallback() -> bool { true }
fn default_portfolio_backend() -> String { "sqlite".to_string() }

#[derive(Debug, Clone, Deserialize)]
pub struct LlmConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_llm_url")]
    pub url: String,
    /// Метка модели для журнала (фактическое имя файла GGUF).
    #[serde(default = "default_model")]
    pub model: String,
    /// Путь к файлу промпта (prompts/sentiment-vN.md).
    #[serde(default = "default_prompt")]
    pub prompt_path: String,
    #[serde(default = "default_llm_interval")]
    pub interval_secs: u64,
    /// Пакет новостей за проход.
    #[serde(default = "default_batch")]
    pub batch_size: u32,
    /// Скрипт скрытого запуска llama-server (кнопка игрового режима в дашборде).
    #[serde(default = "default_llm_start_script")]
    pub start_script: String,
    /// Промпт AI-брифа рынка для дашборда (prompts/brief-vN.md).
    #[serde(default = "default_brief_prompt")]
    pub brief_prompt: String,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: default_llm_url(),
            model: default_model(),
            prompt_path: default_prompt(),
            interval_secs: default_llm_interval(),
            batch_size: default_batch(),
            start_script: default_llm_start_script(),
            brief_prompt: default_brief_prompt(),
        }
    }
}

fn default_llm_url() -> String { "http://127.0.0.1:8081".to_string() }
fn default_model() -> String { "qwen3.5-9b-q8_0".to_string() }
fn default_prompt() -> String { "prompts/sentiment-v1.md".to_string() }
fn default_llm_interval() -> u64 { 60 }
fn default_batch() -> u32 { 20 }
fn default_llm_start_script() -> String { "run-llm-hidden.vbs".to_string() }
fn default_brief_prompt() -> String { "prompts/brief-v1.md".to_string() }

/// Извлекает system-промпт из markdown-файла: первый ```-блок после "## system".
/// Общий загрузчик для классификатора (trader-sentiment) и AI-брифа (trader-web).
pub fn load_system_prompt(path: &str) -> Result<String> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("не могу прочитать промпт {path}"))?;
    let sys_pos = raw.find("## system").context("в промпте нет секции ## system")?;
    let after = &raw[sys_pos..];
    let start = after.find("```").context("нет открывающего ```")? + 3;
    let rest = &after[start..];
    let end = rest.find("```").context("нет закрывающего ```")?;
    Ok(rest[..end].trim().to_string())
}

fn default_web_addr() -> String {
    "127.0.0.1:8080".to_string()
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("не могу прочитать конфиг {}", path.display()))?;
        let cfg: Config = toml::from_str(&raw)
            .with_context(|| format!("битый TOML в {}", path.display()))?;
        anyhow::ensure!(!cfg.sources.is_empty(), "в конфиге нет ни одного источника");
        Ok(cfg)
    }
}

/// Нормализованная новость — единица обмена между ingest и store.
#[derive(Debug, Clone)]
pub struct NewsItem {
    pub source: String,
    pub external_id: Option<String>,
    pub url: String,
    pub title: String,
    pub summary: Option<String>,
    pub lang: String,
    pub published_at: i64,
}

/// FNV-1a от нормализованного заголовка — дедупликация перепечаток
/// одной новости разными источниками. (simhash — отдельной задачей позже.)
pub fn title_hash(title: &str) -> String {
    let norm: String = title
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    let mut h: u64 = 0xcbf29ce484222325;
    for b in norm.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// Детерминированный барьер после LLM: CJK в переведённом поле = копия,
/// а не русский перевод. Латиница для имён и тикеров разрешена.
pub fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| matches!(c,
        '\u{3400}'..='\u{4DBF}' |
        '\u{4E00}'..='\u{9FFF}' |
        '\u{F900}'..='\u{FAFF}'))
}

pub fn now_ts() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------- деньги: Decimal (SPECS §2: float для денег — ошибка ревью) ----------
pub use rust_decimal::Decimal;
pub use rust_decimal::prelude::ToPrimitive;

/// f64 → Decimal на границе (конфиг-проценты, индикаторы, API биржи).
/// round_dp(12) срезает бинарный шум представления f64.
pub fn dec(v: f64) -> Decimal {
    Decimal::from_f64_retain(v).unwrap_or_default().round_dp(12)
}

/// Decimal → f64 на границе отображения (JSON дашборда, отчёты).
/// В денежной математике не использовать.
pub fn dec_f64(d: Decimal) -> f64 {
    d.to_f64().unwrap_or(0.0)
}

/// Cohen's kappa по парам меток (эталон, модель): (accuracy, kappa).
/// Общая метрика калибровки (ADR-002) — используется субкомандой traderd.
pub fn cohen_kappa(pairs: &[(String, String)]) -> (f64, f64) {
    let n = pairs.len() as f64;
    if n == 0.0 { return (0.0, 0.0); }
    let agree = pairs.iter().filter(|(a, b)| a == b).count() as f64;
    let po = agree / n;
    let mut ca: std::collections::HashMap<&str, f64> = Default::default();
    let mut cb: std::collections::HashMap<&str, f64> = Default::default();
    for (a, b) in pairs {
        *ca.entry(a).or_default() += 1.0;
        *cb.entry(b).or_default() += 1.0;
    }
    let pe: f64 = ca.iter()
        .map(|(k, va)| va / n * cb.get(k).copied().unwrap_or(0.0) / n)
        .sum();
    let kappa = if pe < 1.0 { (po - pe) / (1.0 - pe) } else { 1.0 };
    (po, kappa)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kappa_basics() {
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        // полное согласие → kappa 1
        let (po, k) = cohen_kappa(&[s("long", "long"), s("short", "short")]);
        assert_eq!(po, 1.0);
        assert!((k - 1.0).abs() < 1e-9);
        // половина согласия при равномерных метках
        let (po, k) = cohen_kappa(&[s("a", "a"), s("b", "b"), s("a", "b"), s("b", "a")]);
        assert_eq!(po, 0.5);
        assert!((k - 0.0).abs() < 1e-9); // согласие на уровне случайного
        assert_eq!(cohen_kappa(&[]), (0.0, 0.0));
    }

    #[test]
    fn cjk_guard_rejects_copied_translation() {
        assert!(has_cjk("PANews 12 月 14 日消息"));
        assert!(has_cjk("现货黄金跌破 3700 美元"));
        assert!(!has_cjk("Capital B купила 5 BTC за €310 000"));
        assert!(!has_cjk("ФРС сохранила ставку"));
    }
}
