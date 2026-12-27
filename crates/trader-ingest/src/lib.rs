//! trader-ingest: поллеры источников. Таймауты, backoff, graceful skip —
//! упавший источник помечается событием, систему не роняет (SPECS §1).

use anyhow::{Context, Result};
use futures_util::FutureExt;
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;
use trader_core::{Config, NewsItem, SourceConfig, SourceKind};
use trader_store::Store;
use tracing::{info, warn};

// Браузерный UA: часть сайтов (Binance CMS, Cloudflare-фронты) режет/вешает
// запросы с кастомным bot-UA. Проверено 05.12.2026: с browser UA всё отдаётся.
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(UA)
        .timeout(Duration::from_secs(15))
        .build()
        .expect("http client")
}

/// Главный цикл: по задаче на источник, каждый со своим интервалом.
pub async fn run(cfg: Config, store: Arc<Store>) {
    let client = http_client();
    let mut handles = Vec::new();
    for src in cfg.sources {
        let store = Arc::clone(&store);
        let client = client.clone();
        handles.push(tokio::spawn(async move {
            supervised(src, store, client).await;
        }));
    }
    for h in handles {
        let _ = h.await;
    }
}

/// Супервизор источника: poll_loop не должен возвращаться; если задача
/// упала паникой (как WS 05.12) или завершилась — перезапуск через 30с.
/// Источник не умирает навсегда ни при каком сценарии.
async fn supervised(src: SourceConfig, store: Arc<Store>, client: reqwest::Client) {
    loop {
        let src2 = src.clone();
        let store2 = Arc::clone(&store);
        let client2 = client.clone();
        let res = std::panic::AssertUnwindSafe(poll_loop(src2, store2, client2))
            .catch_unwind().await;
        let _ = store.log_event("error", &src.id,
            &format!("задача источника завершилась ({:?}) — автоперезапуск через 30с",
                     res.err().map(|_| "panic").unwrap_or("exit")));
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

async fn poll_loop(src: SourceConfig, store: Arc<Store>, client: reqwest::Client) {
    // Стартовый джиттер, чтобы не дёргать все ленты одновременно.
    tokio::time::sleep(Duration::from_secs((src.id.len() as u64 * 7) % 30)).await;
    let mut fails = 0u32;
    loop {
        match poll_once(&src, &store, &client).await {
            Ok(added) => {
                if fails > 0 {
                    // восстановление после серии сбоев — видно в журнале/отчёте
                    let _ = store.log_event("info", &src.id,
                        &format!("источник восстановился после {} сбоев", fails));
                }
                fails = 0;
                let _ = store.poll_heartbeat(&src.id, true, added);
                if added > 0 {
                    info!(source = %src.id, added, "новые новости");
                }
            }
            Err(e) => {
                fails = (fails + 1).min(4);
                let _ = store.poll_heartbeat(&src.id, false, 0);
                warn!(source = %src.id, error = %e, "источник недоступен — пропускаю");
                let _ = store.log_event("warn", &src.id, &format!("poll failed: {e:#}"));
            }
        }
        // backoff ×2^fails, но не дольше 15 минут: источник всегда возвращается
        // на связь сам, без перезапуска системы
        let sleep_s = (src.interval_secs * (1u64 << fails)).min(900);
        tokio::time::sleep(Duration::from_secs(sleep_s)).await;
    }
}

async fn poll_once(src: &SourceConfig, store: &Store, client: &reqwest::Client) -> Result<usize> {
    match src.kind {
        SourceKind::Rss => poll_rss(src, store, client).await,
        SourceKind::Fng => poll_fng(store, client).await.map(|_| 0),
        SourceKind::Binance => poll_binance(src, store, client).await,
        SourceKind::Cryptocompare => poll_cryptocompare(src, store, client).await,
    }
}

#[derive(Deserialize)]
struct CcResponse {
    #[serde(rename = "Data")]
    data: Vec<CcArticle>,
}
#[derive(Deserialize)]
struct CcArticle {
    id: String,
    title: String,
    url: String,
    #[serde(default)]
    summary: String,
    published_on: i64,
}

/// Разбор ответа CryptoCompare → NewsItem'ы (вынесено для теста).
fn parse_cryptocompare(body: &str, src: &SourceConfig) -> Result<Vec<NewsItem>> {
    let resp: CcResponse = serde_json::from_str(body)
        .context("битый JSON CryptoCompare")?;
    let now = trader_core::now_ts();
    Ok(resp.data.into_iter()
        .filter(|a| !a.title.trim().is_empty() && now - a.published_on <= MAX_NEWS_AGE_SECS)
        .map(|a| NewsItem {
            source: src.id.clone(),
            external_id: Some(a.id),
            url: a.url,
            title: a.title.trim().to_string(),
            summary: if a.summary.is_empty() { None }
                     else { Some(a.summary.chars().take(600).collect()) },
            lang: src.lang.clone(),
            published_at: a.published_on,
        })
        .collect())
}

/// Агрегатор CryptoCompare (CoinDesk Data): десятки крипто-СМИ одним API.
/// Бесплатный ключ — в url конфига; без ключа API отвечает 401.
async fn poll_cryptocompare(src: &SourceConfig, store: &Store, client: &reqwest::Client) -> Result<usize> {
    let body = client.get(&src.url)
        .send().await?.error_for_status()?.text().await?;
    let mut added = 0usize;
    for item in parse_cryptocompare(&body, src)? {
        if store.insert_news(&item)? {
            added += 1;
        }
    }
    Ok(added)
}

#[derive(Deserialize)]
struct BinanceResponse {
    data: BinanceData,
}
#[derive(Deserialize)]
struct BinanceData {
    catalogs: Vec<BinanceCatalog>,
}
#[derive(Deserialize)]
struct BinanceCatalog {
    articles: Option<Vec<BinanceArticle>>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinanceArticle {
    id: i64,
    code: String,
    title: String,
    release_date: i64,
}

/// Официальные анонсы Binance (листинги = сильный ценовой сигнал).
/// Публичный cms API, без ключа. URL статьи — по её code.
async fn poll_binance(src: &SourceConfig, store: &Store, client: &reqwest::Client) -> Result<usize> {
    let resp: BinanceResponse = client.get(&src.url)
        .send().await?.error_for_status()?.json().await?;
    let mut added = 0usize;
    for cat in resp.data.catalogs {
        for a in cat.articles.unwrap_or_default() {
            let published = a.release_date / 1000;
            if trader_core::now_ts() - published > MAX_NEWS_AGE_SECS { continue; }
            let item = NewsItem {
                source: src.id.clone(),
                external_id: Some(a.id.to_string()),
                url: format!("https://www.binance.com/en/support/announcement/{}", a.code),
                title: a.title.trim().to_string(),
                summary: None,
                lang: src.lang.clone(),
                published_at: published,
            };
            if store.insert_news(&item)? {
                added += 1;
            }
        }
    }
    Ok(added)
}

/// Новости старше этого возраста не принимаем: исторический backfill фида
/// (eth_blog 05.12: 643 старых поста разом) жжёт GPU на разметку не-сигналов
/// и шумит журналом stale_signal. Veto stale_signal в paper — вторая линия.
const MAX_NEWS_AGE_SECS: i64 = 48 * 3600;

async fn poll_rss(src: &SourceConfig, store: &Store, client: &reqwest::Client) -> Result<usize> {
    // Гибрид: reqwest (основной) → при сбое системный curl с редиректами.
    // На этой машине поведение CDN нестабильно: часть фидов отдаётся только
    // одному из стеков, причём меняется со временем (троттлинг/DPI).
    let body = match client.get(&src.url).send().await {
        Ok(r) => match r.error_for_status() {
            Ok(r) => match r.bytes().await {
                Ok(b) if b.len() > 200 => Some(b.to_vec()),
                _ => curl_rss(&src.url).await?,
            },
            Err(_) => curl_rss(&src.url).await?,
        },
        Err(_) => curl_rss(&src.url).await?,
    };
    // None = фид жив, но пуст (200 OK, < 200 байт): это успех с нулём новостей,
    // а не сбой — иначе пустые ленты крутят fails и backoff (solanadaily).
    let Some(body) = body else { return Ok(0) };
    let feed = feed_rs::parser::parse(&body[..])
        .with_context(|| format!("не парсится фид {}", src.url))?;

    let mut added = 0usize;
    let mut backfill_skipped = 0usize;
    for entry in feed.entries {
        let title = entry.title.map(|t| t.content).unwrap_or_default().trim().to_string();
        if title.is_empty() {
            continue;
        }
        let url = entry
            .links
            .first()
            .map(|l| l.href.clone())
            .unwrap_or_else(|| src.url.clone());
        let published = entry
            .published
            .or(entry.updated)
            .map(|d| d.timestamp())
            .unwrap_or_else(trader_core::now_ts);
        if trader_core::now_ts() - published > MAX_NEWS_AGE_SECS {
            backfill_skipped += 1;
            continue;
        }
        let summary = entry
            .summary
            .map(|s| s.content)
            .map(|s| strip_html(&s))
            .map(|s| s.chars().take(600).collect());
        let item = NewsItem {
            source: src.id.clone(),
            external_id: Some(entry.id),
            url,
            title,
            summary,
            lang: src.lang.clone(),
            published_at: published,
        };
        if store.insert_news(&item)? {
            added += 1;
        }
    }
    if backfill_skipped > 0 {
        // однократно видно в логе; в heartbeat не пишем — это не сбой
        info!(source = %src.id, backfill_skipped, "исторический backfill отфильтрован");
    }
    Ok(added)
}

/// curl-фолбэк: -f (ошибка на HTTP≠2xx), -L (редиректы), identity по умолчанию.
/// Some(body) — контент; None — фид жив, но пуст; Err — транспортный сбой.
async fn curl_rss(url: &str) -> Result<Option<Vec<u8>>> {
    let out = tokio::process::Command::new("curl")
        .args(["-s", "-f", "-L", "-m", "30", "-A", UA, url])
        .output().await
        .context("запуск curl")?;
    anyhow::ensure!(out.status.success(), "curl exit {:?}", out.status.code());
    if out.stdout.len() <= 200 { return Ok(None); }
    Ok(Some(out.stdout))
}

#[derive(Deserialize)]
struct FngResponse {    data: Vec<FngPoint>,
}
#[derive(Deserialize)]
struct FngPoint {
    value: String,
    value_classification: String,
    timestamp: String,
}

async fn poll_fng(store: &Store, client: &reqwest::Client) -> Result<()> {
    let resp: FngResponse = client
        .get("https://api.alternative.me/fng/?limit=1")
        .send().await?.error_for_status()?
        .json().await?;
    if let Some(p) = resp.data.first() {
        let ts: i64 = p.timestamp.parse().unwrap_or_else(|_| trader_core::now_ts());
        let value: i64 = p.value.parse().unwrap_or(-1);
        store.upsert_fng(ts, value, &p.value_classification)?;
        info!(value, classification = %p.value_classification, "Fear & Greed");
    }
    Ok(())
}

/// Минимальная чистка HTML в summary (без внешних зависимостей).
fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cryptocompare_parse_and_age_filter() {
        let now = trader_core::now_ts();
        let fresh = now - 3600;
        let stale = now - 5 * 86400;
        let body = format!(r#"{{"Data":[
            {{"id":"1","title":"BTC hits new level","url":"https://x/1","summary":"s","published_on":{fresh}}},
            {{"id":"2","title":"Old backfill","url":"https://x/2","summary":"","published_on":{stale}}},
            {{"id":"3","title":"  ","url":"https://x/3","summary":"","published_on":{fresh}}}
        ]}}"#);
        let src = SourceConfig { id: "cc".into(), kind: SourceKind::Cryptocompare,
            url: "u".into(), interval_secs: 300, lang: "en".into() };
        let items = parse_cryptocompare(&body, &src).unwrap();
        // старьё и пустые заголовки отфильтрованы
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "BTC hits new level");
        assert_eq!(items[0].external_id.as_deref(), Some("1"));
        assert_eq!(items[0].published_at, fresh);
        // битый JSON — ошибка, не паника
        assert!(parse_cryptocompare("not json", &src).is_err());
    }
}
