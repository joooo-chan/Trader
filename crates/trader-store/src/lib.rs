//! trader-store: SQLite (WAL), миграции, репозитории. Деньги/цены — TEXT, не float.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::path::Path;
use std::sync::Mutex;
use trader_core::{dec_f64, now_ts, title_hash, Decimal, NewsItem};

const MIGRATION_0001: &str = include_str!("../../../migrations/0001_init.sql");
const MIGRATION_0002: &str = include_str!("../../../migrations/0002_sentiment.sql");
const MIGRATION_0003: &str = include_str!("../../../migrations/0003_trading.sql");
const MIGRATION_0004: &str = include_str!("../../../migrations/0004_source_health.sql");
const MIGRATION_0005: &str = include_str!("../../../migrations/0005_indicators.sql");
const MIGRATION_0006: &str = include_str!("../../../migrations/0006_multi_position.sql");
const MIGRATION_0007: &str = include_str!("../../../migrations/0007_trailing.sql");
const MIGRATION_0008: &str = include_str!("../../../migrations/0008_signal_outcomes.sql");
const MIGRATION_0009: &str = include_str!("../../../migrations/0009_candles.sql");
const MIGRATION_0010: &str = include_str!("../../../migrations/0010_deposits_i18n.sql");
const MIGRATION_0011: &str = include_str!("../../../migrations/0011_fees.sql");
const MIGRATION_0012: &str = include_str!("../../../migrations/0012_prices_idx.sql");
const MIGRATION_0013: &str = include_str!("../../../migrations/0013_indicator_confirm.sql");
const MIGRATION_0014: &str = include_str!("../../../migrations/0014_oi_change.sql");
const MIGRATION_0015: &str = include_str!("../../../migrations/0015_outcome_context.sql");
const MIGRATION_0016: &str = include_str!("../../../migrations/0016_pending_limits.sql");
const MIGRATION_0017: &str = include_str!("../../../migrations/0017_real_equity.sql");
const MIGRATION_0018: &str = include_str!("../../../migrations/0018_real_deposits.sql");
const MIGRATION_0019: &str = include_str!("../../../migrations/0019_funding_ramp.sql");
const MIGRATION_0020: &str = include_str!("../../../migrations/0020_adl_suppressed.sql");
const MIGRATION_0021: &str = include_str!("../../../migrations/0021_heartbeats.sql");
const MIGRATION_0022: &str = include_str!("../../../migrations/0022_equity_source.sql");
const MIGRATION_0023: &str = include_str!("../../../migrations/0023_news_summary_ru.sql");

pub struct Store {
    conn: Mutex<Connection>,
}

#[derive(Debug, Serialize)]
pub struct NewsRow {
    pub id: i64,
    pub source: String,
    pub url: String,
    pub title: String,
    pub summary: Option<String>,
    pub lang: String,
    pub published_at: i64,
    pub direction: Option<String>,
    pub confidence: Option<f64>,
    pub kind: Option<String>,
    pub rationale: Option<String>,
    pub title_ru: Option<String>,
    pub summary_ru: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SentimentStats {
    pub total: i64,
    pub parse_failures: i64,
    pub avg_latency_ms: f64,
    pub by_kind: std::collections::HashMap<String, i64>,
    pub by_dir: std::collections::HashMap<String, i64>,
    /// Торгуемые сигналы: kind='signal' И направление long/short.
    /// kind='signal' с direction='neutral' — не кандидаты на вход (см. движок).
    pub signals_directional: i64,
}

#[derive(Debug, Serialize)]
pub struct SourceStat {
    pub source: String,
    pub count: i64,
    pub last_fetched: Option<i64>,
    pub last_poll: Option<i64>,
    pub last_ok: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct FngRow {
    pub ts: i64,
    pub value: i64,
    pub classification: String,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        let conn = Connection::open(path)
            .with_context(|| format!("не могу открыть БД {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let migrations = [MIGRATION_0001, MIGRATION_0002, MIGRATION_0003, MIGRATION_0004,
                          MIGRATION_0005, MIGRATION_0006, MIGRATION_0007, MIGRATION_0008, MIGRATION_0009, MIGRATION_0010,
                          MIGRATION_0011, MIGRATION_0012, MIGRATION_0013, MIGRATION_0014,
                          MIGRATION_0015, MIGRATION_0016, MIGRATION_0017, MIGRATION_0018,
                          MIGRATION_0019, MIGRATION_0020, MIGRATION_0021, MIGRATION_0022,
                          MIGRATION_0023];
        // Честный учёт миграций таблицей: ошибка миграции фатальна (частично
        // применённая схема хуже остановки). Раньше ошибки гасились по
        // подстроке «duplicate column» — это маскировало частичное применение.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations(
               version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL)")?;
        {
            let n: i64 = conn.query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))?;
            if n == 0 && version > 0 {
                // legacy-база (учёт был по PRAGMA user_version): версии
                // 1..=version уже применены старым механизмом — засеваем
                for v in 1..=version {
                    conn.execute(
                        "INSERT OR IGNORE INTO schema_migrations(version, applied_at)
                         VALUES (?1, ?2)", params![v, now_ts()])?;
                }
            }
        }
        let applied: std::collections::HashSet<i64> = {
            let mut st = conn.prepare("SELECT version FROM schema_migrations")?;
            let rows = st.query_map([], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter().collect()
        };
        for (i, m) in migrations.iter().enumerate() {
            let v = (i + 1) as i64;
            if applied.contains(&v) { continue; }
            conn.execute_batch(m)
                .with_context(|| format!("миграция {v:04}"))?;
            conn.execute(
                "INSERT INTO schema_migrations(version, applied_at) VALUES (?1, ?2)",
                params![v, now_ts()])?;
        }
        conn.pragma_update(None, "user_version", migrations.len() as i64)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// true = вставили новую; false = дубль (по source+url или по title_hash).
    /// Дедуп по заголовку — с окном 30 дней: без окна одинаковый заголовок
    /// блокировался бы навсегда, а регулярные рубрики («FOMC statement»,
    /// weekly-дайджесты) повторяются месяцами.
    pub fn insert_news(&self, item: &NewsItem) -> Result<bool> {
        let hash = title_hash(&item.title);
        let conn = self.conn.lock().unwrap();

        let dup: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM news WHERE title_hash = ?1 AND fetched_at > ?2)",
            params![hash, now_ts() - 30 * 86400],
            |r| r.get(0),
        )?;
        if dup {
            return Ok(false);
        }

        let n = conn.execute(
            "INSERT OR IGNORE INTO news
             (source, external_id, url, title, summary, lang, published_at, fetched_at, title_hash)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                item.source, item.external_id, item.url, item.title, item.summary,
                item.lang, item.published_at, now_ts(), hash
            ],
        )?;
        Ok(n > 0)
    }

    /// Лента новостей с сентиментом (LEFT JOIN — новость может быть не размечена).
    pub fn latest_news(&self, limit: u32) -> Result<Vec<NewsRow>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT n.id, n.source, n.url, n.title, n.summary, n.lang, n.published_at,
                    s.direction, s.confidence, s.kind, s.rationale, s.title_ru, s.summary_ru
             FROM news n LEFT JOIN sentiment s ON s.news_id = n.id
             ORDER BY n.published_at DESC LIMIT ?1",
        )?;
        let rows = st
            .query_map(params![limit], |r| {
                Ok(NewsRow {
                    id: r.get(0)?, source: r.get(1)?, url: r.get(2)?,
                    title: r.get(3)?, summary: r.get(4)?, lang: r.get(5)?,
                    published_at: r.get(6)?,
                    direction: r.get(7)?, confidence: r.get(8)?,
                    kind: r.get(9)?, rationale: r.get(10)?, title_ru: r.get(11)?,
                    summary_ru: r.get(12)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Сводка по сентименту для дашборда.
    pub fn sentiment_stats(&self) -> Result<SentimentStats> {
        let conn = self.conn.lock().unwrap();
        let total: i64 = conn.query_row("SELECT COUNT(*) FROM sentiment", [], |r| r.get(0))?;
        let fails: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sentiment WHERE parse_failure=1", [], |r| r.get(0))?;
        let avg_lat: f64 = conn.query_row(
            "SELECT COALESCE(AVG(latency_ms),0) FROM sentiment", [], |r| r.get(0))?;
        let mut st = conn.prepare(
            "SELECT kind, COUNT(*) FROM sentiment GROUP BY kind")?;
        let mut by_kind = std::collections::HashMap::new();
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for r in rows { let (k, v) = r?; by_kind.insert(k, v); }
        let mut st = conn.prepare(
            "SELECT direction, COUNT(*) FROM sentiment GROUP BY direction")?;
        let mut by_dir = std::collections::HashMap::new();
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for r in rows { let (k, v) = r?; by_dir.insert(k, v); }
        let signals_directional: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sentiment WHERE kind='signal'
             AND direction IN ('long','short')", [], |r| r.get(0))?;
        Ok(SentimentStats { total, parse_failures: fails, avg_latency_ms: avg_lat,
                            by_kind, by_dir, signals_directional })
    }

    /// Новости в очереди на разметку (не размечены).
    pub fn sentiment_queue_depth(&self) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM news n LEFT JOIN sentiment s ON s.news_id = n.id
             WHERE s.news_id IS NULL", [], |r| r.get(0))?)
    }

    pub fn news_count(&self) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row("SELECT COUNT(*) FROM news", [], |r| r.get(0))?)
    }

    /// Счётчики потока за период — контекст для AI-брифа.
    pub fn flow_counts_since(&self, ts: i64) -> Result<(i64, i64)> {
        let conn = self.conn.lock().unwrap();
        let news: i64 = conn.query_row(
            "SELECT COUNT(*) FROM news WHERE fetched_at > ?1", params![ts], |r| r.get(0))?;
        let signals: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sentiment WHERE kind='signal' AND created_at > ?1",
            params![ts], |r| r.get(0))?;
        Ok((news, signals))
    }

    /// Heartbeat опроса источника (пишется при КАЖДОМ опросе).
    /// last_added — ВРЕМЯ последнего опроса, принёсшего новости (не счётчик:
    /// раньше сюда писался count, и мониторинг видел «timestamp» 0/3 — отчёт 05.12).
    pub fn poll_heartbeat(&self, source: &str, ok: bool, added: usize) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO source_health (source, last_poll, last_ok, last_added, fails)
             VALUES (?1, ?2, CASE WHEN ?6 THEN ?3 END,
                     CASE WHEN ?4 > 0 THEN ?2 ELSE 0 END, ?5)
             ON CONFLICT(source) DO UPDATE SET
               last_poll=?2,
               last_ok=CASE WHEN ?6 THEN ?3 ELSE last_ok END,
               last_added=CASE WHEN ?4 > 0 THEN ?2 ELSE last_added END,
               fails=CASE WHEN ?6 THEN 0 ELSE fails+?5 END",
            params![source, now_ts(), now_ts(), added as i64,
                    if ok {0} else {1}, ok],
        )?;
        Ok(())
    }

    /// Retention (07.12: росли бесконечно): события 14 сут, эквити 30 сут,
    /// свечи 90 сут. Вызывается фоновой петлёй market (раз в сутки).
    pub fn prune_history(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = now_ts();
        conn.execute("DELETE FROM events WHERE ts < ?1", params![now - 14 * 86400])?;
        conn.execute("DELETE FROM equity_snapshots WHERE ts < ?1", params![now - 30 * 86400])?;
        conn.execute("DELETE FROM real_equity WHERE ts < ?1", params![now - 30 * 86400])?;
        conn.execute("DELETE FROM candles WHERE ts < ?1", params![now - 90 * 86400])?;
        Ok(())
    }

    pub fn source_stats(&self) -> Result<Vec<SourceStat>> {
        let conn = self.conn.lock().unwrap();
        // объединяем счётчики новостей с heartbeat'ами опросов
        let mut map: std::collections::HashMap<String, SourceStat> = std::collections::HashMap::new();
        {
            let mut st = conn.prepare(
                "SELECT source, COUNT(*), MAX(fetched_at) FROM news GROUP BY source")?;
            let rows = st.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<i64>>(2)?))
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            for (source, count, last_fetched) in rows {
                map.insert(source.clone(), SourceStat { source, count, last_fetched,
                                                        last_poll: None, last_ok: None });
            }
        }
        {
            let mut st = conn.prepare("SELECT source, last_poll, last_ok FROM source_health")?;
            let rows = st.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<i64>>(2)?))
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            for (source, last_poll, last_ok) in rows {
                map.entry(source.clone()).and_modify(|e| { e.last_poll = Some(last_poll); e.last_ok = last_ok; })
                   .or_insert(SourceStat { source, count: 0, last_fetched: None,
                                           last_poll: Some(last_poll), last_ok });
            }
        }
        let mut out: Vec<_> = map.into_values().collect();
        out.sort_by(|a, b| a.source.cmp(&b.source));
        Ok(out)
    }

    pub fn upsert_fng(&self, ts: i64, value: i64, classification: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO fng (ts, value, classification) VALUES (?1,?2,?3)",
            params![ts, value, classification],
        )?;
        Ok(())
    }

    pub fn latest_fng(&self) -> Result<Option<FngRow>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT ts, value, classification FROM fng ORDER BY ts DESC LIMIT 1",
        )?;
        let mut rows = st.query_map([], |r| {
            Ok(FngRow { ts: r.get(0)?, value: r.get(1)?, classification: r.get(2)? })
        })?;
        Ok(rows.next().transpose()?)
    }

    pub fn log_event(&self, level: &str, component: &str, message: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO events (ts, level, component, message) VALUES (?1,?2,?3,?4)",
            params![now_ts(), level, component, message],
        )?;
        Ok(())
    }

    /// Новости без сентимент-разметки (очередь для классификатора).
    pub fn unclassified_news(&self, limit: u32) -> Result<Vec<UnclassifiedNews>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT n.id, n.source, n.title, n.summary, n.lang
             FROM news n LEFT JOIN sentiment s ON s.news_id = n.id
             WHERE s.news_id IS NULL
             ORDER BY n.published_at DESC LIMIT ?1",
        )?;
        let rows = st
            .query_map(params![limit], |r| {
                Ok(UnclassifiedNews {
                    id: r.get(0)?, source: r.get(1)?, title: r.get(2)?,
                    summary: r.get(3)?, lang: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_sentiment(
        &self, news_id: i64, model: &str, tier: &str, escalated: bool,
        direction: &str, confidence: f64, kind: &str, assets_json: &str,
        rationale: &str, parse_failure: bool, latency_ms: i64, prompt_v: &str,
        title_ru: &str, summary_ru: &str,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO sentiment
             (news_id, model, tier, escalated, direction, confidence, kind,
              assets, rationale, parse_failure, latency_ms, created_at, prompt_v,
              title_ru, summary_ru)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
            params![
                news_id, model, tier, escalated as i64, direction, confidence,
                kind, assets_json, rationale, parse_failure as i64, latency_ms, now_ts(),
                prompt_v, title_ru, summary_ru
            ],
        )?;
        Ok(())
    }
}

#[derive(Debug)]
pub struct UnclassifiedNews {
    pub id: i64,
    pub source: String,
    pub title: String,
    pub summary: Option<String>,
    pub lang: String,
}

// ---------- этап 2: рынок и бумажная торговля ----------

impl Store {
    pub fn insert_price(&self, ts: i64, coin: &str, price: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO market_prices (ts, coin, price) VALUES (?1,?2,?3)",
            params![ts, coin, price],
        )?;
        Ok(())
    }

    /// Retention тиков: удалить цены старше cutoff (таблица растёт ~250k
    /// строк/сутки; для исходов сигналов нужны только последние сутки+).
    pub fn prune_prices(&self, cutoff: i64) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.execute("DELETE FROM market_prices WHERE ts < ?1", params![cutoff])?)
    }

    /// published_at новости по id — для проверки возраста сигнала на
    /// исполнении отложенных лимитов (07.12).
    pub fn news_published_at(&self, news_id: i64) -> Result<Option<i64>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare("SELECT published_at FROM news WHERE id = ?1")?;
        let mut rows = st.query_map(params![news_id], |r| r.get::<_, i64>(0))?;
        Ok(rows.next().transpose()?)
    }

    pub fn latest_price(&self, coin: &str) -> Result<Option<Decimal>> {        Ok(self.latest_price_ts(coin)?.map(|(p, _)| p))
    }

    /// Цена + время тика (для проверки свежести рынка перед входом).
    pub fn latest_price_ts(&self, coin: &str) -> Result<Option<(Decimal, i64)>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT price, ts FROM market_prices WHERE coin=?1 ORDER BY ts DESC LIMIT 1")?;
        let mut rows = st.query_map(params![coin], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        Ok(rows.next().transpose()?
            .and_then(|(s, ts)| s.parse().ok().map(|p: Decimal| (p, ts))))
    }

    /// Направленные сигналы без intent'а. Возраст НЕ фильтруем здесь:
    /// движок сам различает «слишком свежий» (подождёт), «окно входа» и
    /// «протухший» (разовый veto stale_signal, чтобы не висели вечно).
    pub fn unprocessed_signals(&self, min_conf: f64, _max_age_secs: i64) -> Result<Vec<SignalRow>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT s.news_id, s.direction, s.confidence, n.title, n.published_at, s.assets
             FROM sentiment s
             JOIN news n ON n.id = s.news_id
             LEFT JOIN intents i ON i.news_id = s.news_id
             WHERE s.kind = 'signal' AND s.direction IN ('long','short')
               AND s.confidence >= ?1 AND s.parse_failure = 0
               AND i.id IS NULL
             ORDER BY n.published_at DESC")?;
        let rows = st
            .query_map(params![min_conf], |r| {
                Ok(SignalRow {
                    news_id: r.get(0)?, direction: r.get(1)?, confidence: r.get(2)?,
                    title: r.get(3)?, published_at: r.get(4)?,
                    assets: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn insert_intent(&self, news_id: i64, action: &str, reason: &str, verdict: &str) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO intents (news_id, action, reason, risk_verdict, created_at)
             VALUES (?1,?2,?3,?4,?5)",
            params![news_id, action, reason, verdict, now_ts()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn open_position(&self, coin: &str, side: &str, entry: Decimal, size: Decimal,
                         stop: Decimal, tp: Decimal) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO positions (coin, side, entry_price, size_btc, stop_price, tp_price, status, opened_at)
             VALUES (?1,?2,?3,?4,?5,?6,'open',?7)",
            params![coin, side, fmt_dec(entry), fmt_dec(size), fmt_dec(stop), fmt_dec(tp), now_ts()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Все открытые позиции (мультипозиции: несколько монет и несколько на монету).
    pub fn get_open_positions(&self) -> Result<Vec<PositionRow>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT id, coin, side, entry_price, size_btc, stop_price, tp_price, peak_price, opened_at,
                    funding_accrued
             FROM positions WHERE status='open' ORDER BY id")?;
        let rows = st.query_map([], |r| {
            Ok(PositionRow {
                id: r.get(0)?, coin: r.get(1)?, side: r.get(2)?,
                entry_price: parse_dec(&r.get::<_, String>(3)?),
                size_btc: parse_dec(&r.get::<_, String>(4)?),
                stop_price: parse_dec(&r.get::<_, String>(5)?),
                tp_price: parse_dec(&r.get::<_, String>(6)?),
                peak_price: r.get::<_, Option<String>>(7)?.map(|s| parse_dec(&s)),
                opened_at: r.get(8)?,
                funding_accrued: parse_dec(&r.get::<_, String>(9)?),
            })
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Накопленный funding позиции (перезапись накопленного значения).
    pub fn update_funding_accrued(&self, id: i64, accrued: Decimal) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE positions SET funding_accrued = ?1 WHERE id = ?2",
            params![fmt_dec(accrued), id])?;
        Ok(())
    }

    /// Сумма фиат-рампа в рублях по аккаунту (0 — не записано).
    pub fn real_ramp_rub(&self, venue: &str) -> Result<Decimal> {
        let conn = self.conn.lock().unwrap();
        let s: Option<f64> = conn.query_row(
            "SELECT SUM(CAST(fiat_rub AS REAL)) FROM real_deposits WHERE venue = ?1",
            params![venue], |r| r.get(0))?;
        Ok(s.map(trader_core::dec).unwrap_or(Decimal::ZERO))
    }

    /// Трейлинг: обновить пик и (только в сторону ужесточения) стоп.
    pub fn update_trailing(&self, id: i64, peak: Decimal, new_stop: Decimal) -> Result<()> {        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE positions SET peak_price=?1, stop_price=?2 WHERE id=?3",
            params![fmt_dec(peak), fmt_dec(new_stop), id],
        )?;
        Ok(())
    }

    // ---------- ордера/филы (этап 3, SPECS §2) ----------

    /// Идемпотентная запись ордера: client_oid UNIQUE — повторная отправка
    /// после таймаута не создаёт дубль. Возвращает id (нового или имеющегося).
    pub fn insert_order(&self, intent_id: i64, client_oid: &str, venue: &str,
                        side: &str, size: Decimal, status: &str) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO orders (intent_id, client_oid, venue, side, size_btc, status, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![intent_id, client_oid, venue, side, fmt_dec(size), status, now_ts()],
        )?;
        let id: i64 = conn.query_row("SELECT id FROM orders WHERE client_oid=?1",
                                     params![client_oid], |r| r.get(0))?;
        Ok(id)
    }

    pub fn set_order_status(&self, client_oid: &str, status: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE orders SET status=?1 WHERE client_oid=?2",
                     params![status, client_oid])?;
        Ok(())
    }

    /// Статус ордера по client_oid (None = такого ещё не отправляли).
    pub fn order_status(&self, client_oid: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare("SELECT status FROM orders WHERE client_oid=?1")?;
        let mut rows = st.query_map(params![client_oid], |r| r.get::<_, String>(0))?;
        Ok(rows.next().transpose()?)
    }

    /// Intent для действий exec-контура (без привязки к новости).
    pub fn insert_exec_intent(&self, action: &str, reason: &str, verdict: &str) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO intents (news_id, action, reason, risk_verdict, created_at)
             VALUES (NULL,?1,?2,?3,?4)",
            params![action, reason, verdict, now_ts()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Был ли исполненный exec-ордер по монете (для детектора ADL/ликвидации:
    /// позиция была открыта нами, а на бирже её больше нет). Монета ищется
    /// в reason связанного intent — у orders своей колонки coin нет.
    pub fn has_filled_exec_order(&self, coin: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM orders o JOIN intents i ON i.id = o.intent_id
             WHERE i.action='exec_rebalance' AND i.reason LIKE '%'||?1||'%'
               AND o.status='filled')",
            params![coin], |r| r.get(0))?)
    }

    /// Heartbeat компонента: вотчдог меряет живость цикла, а не болтливость
    /// журнала (07.12: exec в равновесии молчал 17 минут — health кричал,
    /// хотя зеркало работало). Upsert: последний бит.
    pub fn heartbeat(&self, component: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO heartbeats(component, ts) VALUES (?1,?2)
             ON CONFLICT(component) DO UPDATE SET ts=excluded.ts",
            params![component, now_ts()])?;
        Ok(())
    }

    pub fn last_heartbeat(&self, component: &str) -> Result<Option<i64>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT ts FROM heartbeats WHERE component=?1",
            params![component], |r| r.get(0)).optional()?)
    }

    /// ADL-блок монеты: позиция исчезла с биржи не по нашему ордеру,
    /// переоткрытие запрещено до ручного разбора. Персистентно по venue —
    /// рестарт сервиса блок НЕ снимает (инцидент 07.12: in-memory HashSet
    /// сбрасывался каждым рестартом → спам critical + перевыставление
    /// подавленной монеты). Снимается только осознанно: paper закрыл цель
    /// (exec сам зовёт clear_adl_suppressed) или ручной разбор — кнопкой
    /// «снять блок» в мониторинге (POST /api/adl/clear) либо напрямую в БД.
    pub fn set_adl_suppressed(&self, venue: &str, coin: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO adl_suppressed(venue, coin, ts) VALUES (?1,?2,?3)
             ON CONFLICT(venue, coin) DO NOTHING",
            params![venue, coin, now_ts()])?;
        Ok(())
    }

    pub fn clear_adl_suppressed(&self, venue: &str, coin: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM adl_suppressed WHERE venue=?1 AND coin=?2",
            params![venue, coin])?;
        Ok(())
    }

    pub fn adl_suppressed(&self, venue: &str) -> Result<std::collections::HashSet<String>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT coin FROM adl_suppressed WHERE venue=?1")?;
        let rows = st.query_map(params![venue], |r| r.get(0))?
            .collect::<rusqlite::Result<std::collections::HashSet<String>>>()?;
        Ok(rows)
    }

    pub fn insert_fill(&self, order_id: i64, price: Decimal, size: Decimal, fee: Decimal) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO fills (order_id, price, size_btc, fee_usdc, filled_at)
             VALUES (?1,?2,?3,?4,?5)",
            params![order_id, fmt_dec(price), fmt_dec(size), fmt_dec(fee), now_ts()],
        )?;
        Ok(())
    }

    /// Эквити на момент <= ts (ближайший снапшот) — для дневного стоп-предела.
    /// source: 'paper' (виртуальная песочница) или 'venue' (реальный счёт).
    pub fn equity_at_or_before(&self, ts: i64) -> Result<Option<Decimal>> {
        self.equity_at_or_before_src(ts, "paper")
    }

    /// То же по конкретной кривой: риск-гейты venue-эпохи не должны
    /// подсматривать бумажную историю и наоборот (миграция 07.12: пик
    /// бумажных $11 397 вечно держал бы реальные $1194 в «просадке −89%»).
    pub fn equity_at_or_before_src(&self, ts: i64, source: &str) -> Result<Option<Decimal>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT equity_usdc FROM equity_snapshots
             WHERE ts <= ?1 AND source = ?2 ORDER BY ts DESC LIMIT 1")?;
        let mut rows = st.query_map(params![ts, source], |r| r.get::<_, String>(0))?;
        Ok(rows.next().transpose()?.map(|s| parse_dec(&s)))
    }

    // ---------- журнал исходов сигналов (0008) ----------

    /// Фиксируем сигнал, цену t0 и контекст индикаторов (для бэктестов).
    /// Идемпотентно (news_id — PK).
    pub fn insert_outcome(&self, news_id: i64, coin: &str, direction: &str,
                          confidence: f64, price0: f64,
                          ind: Option<&IndicatorRow>) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO signal_outcomes
             (news_id, coin, direction, confidence, t0, price0,
              atr, ema_fast, ema_slow, funding, vol_spike)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![news_id, coin, direction, confidence, now_ts(), price0,
                    ind.and_then(|i| i.atr), ind.and_then(|i| i.ema_fast),
                    ind.and_then(|i| i.ema_slow), ind.and_then(|i| i.funding),
                    ind.and_then(|i| i.vol_spike)],
        )?;
        Ok(())
    }

    /// Сигналы, у которых наступил срок очередного замера (1ч/4ч/24ч).
    /// Окно измерения ограничено: тик ищется ±900с вокруг срока, и если срок
    /// прошёл больше 30 минут назад, тик в том историческом окне уже не
    /// появится — строка перестаёт выбираться (иначе неизмеримые сигналы
    /// с NULL крутились бы в выборке вечно; отчёт 05.12: 8 «вечных» NULL).
    pub fn due_outcomes(&self) -> Result<Vec<OutcomeRow>> {
        let conn = self.conn.lock().unwrap();
        let now = now_ts();
        let mut st = conn.prepare(
            "SELECT news_id, coin, direction, t0, price0, r1h, r4h, r24h
             FROM signal_outcomes
             WHERE (r1h IS NULL AND t0 <= ?1 - 3600 AND t0 >= ?1 - 3600 - 1800)
                OR (r4h IS NULL AND t0 <= ?1 - 14400 AND t0 >= ?1 - 14400 - 1800)
                OR (r24h IS NULL AND t0 <= ?1 - 86400 AND t0 >= ?1 - 86400 - 1800)")?;
        let rows = st.query_map(params![now], |r| {
            Ok(OutcomeRow {
                news_id: r.get(0)?, coin: r.get(1)?, direction: r.get(2)?,
                t0: r.get(3)?, price0: r.get(4)?,
                r1h: r.get(5)?, r4h: r.get(6)?, r24h: r.get(7)?,
            })
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Цена тика, ближайшая к target (±tolerance сек) — из нашей тиковой истории.
    pub fn price_near(&self, coin: &str, target: i64, tolerance: i64) -> Result<Option<f64>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT price FROM market_prices
             WHERE coin=?1 AND ts BETWEEN ?2 AND ?3
             ORDER BY abs(ts - ?4) LIMIT 1")?;
        let lo = target - tolerance;
        let hi = target + tolerance;
        let mut rows = st.query_map(params![coin, lo, hi, target], |r| r.get::<_, String>(0))?;
        Ok(rows.next().transpose()?.and_then(|s| s.parse().ok()))
    }

    pub fn set_outcome_return(&self, news_id: i64, horizon: &str, value: f64) -> Result<()> {
        let col = match horizon { "r1h" => "r1h", "r4h" => "r4h", "r24h" => "r24h",
                                  _ => anyhow::bail!("bad horizon") };
        let conn = self.conn.lock().unwrap();
        conn.execute(&format!("UPDATE signal_outcomes SET {col}=?1 WHERE news_id=?2"),
                     params![value, news_id])?;
        Ok(())
    }

    /// OHLC-свеча (идемпотентно по coin+ts).
    pub fn upsert_candle(&self, coin: &str, ts: i64, o: f64, h: f64, l: f64, c: f64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO candles (coin, ts, o, h, l, c) VALUES (?1,?2,?3,?4,?5,?6)",
            params![coin, ts, o, h, l, c],
        )?;
        Ok(())
    }

    /// Все 1h-свечи монеты по возрастанию времени (для бэктеста).
    pub fn candles_all(&self, coin: &str) -> Result<Vec<(i64, f64, f64, f64, f64)>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT ts, o, h, l, c FROM candles WHERE coin=?1 ORDER BY ts")?;
        let rows = st.query_map(params![coin], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    // ---------- очередь лимитных входов (миграция 0016) ----------

    /// Сохранить отложенный лимитный вход (переживает рестарт движка).
    #[allow(clippy::too_many_arguments)]
    pub fn save_pending_limit(&self, news_id: i64, coin: &str, side: &str,
                              limit: Decimal, size: Decimal, stop: Decimal,
                              tp: Decimal, expires: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO pending_limits
             (news_id, coin, side, limit_px, size, stop_px, tp_px, expires)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![news_id, coin, side, fmt_dec(limit), fmt_dec(size),
                    fmt_dec(stop), fmt_dec(tp), expires],
        )?;
        Ok(())
    }

    pub fn delete_pending_limit(&self, news_id: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM pending_limits WHERE news_id=?1", params![news_id])?;
        Ok(())
    }

    /// Все живые отложенные лимиты (восстановление после рестарта).
    pub fn load_pending_limits(&self) -> Result<Vec<PendingLimitRow>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT news_id, coin, side, limit_px, size, stop_px, tp_px, expires
             FROM pending_limits")?;
        let rows = st.query_map([], |r| {
            Ok(PendingLimitRow {
                news_id: r.get(0)?, coin: r.get(1)?, side: r.get(2)?,
                limit: parse_dec(&r.get::<_, String>(3)?),
                size: parse_dec(&r.get::<_, String>(4)?),
                stop: parse_dec(&r.get::<_, String>(5)?),
                tp: parse_dec(&r.get::<_, String>(6)?),
                expires: r.get(7)?,
            })
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Размеченные новости за период (для калибровки против внешнего эталона).
    pub fn classified_since(&self, ts: i64) -> Result<Vec<ClassifiedRow>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT n.id, n.title, COALESCE(n.summary,''), n.lang, n.source,
                    s.direction, s.kind, s.confidence
             FROM sentiment s JOIN news n ON n.id = s.news_id
             WHERE s.created_at > ?1 AND s.parse_failure = 0
             ORDER BY n.published_at")?;
        let rows = st.query_map(params![ts], |r| {
            Ok(ClassifiedRow {
                news_id: r.get(0)?, title: r.get(1)?, summary: r.get(2)?,
                lang: r.get(3)?, source: r.get(4)?, direction: r.get(5)?,
                kind: r.get(6)?, confidence: r.get(7)?,
            })
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Направленные сигналы за окно (для бэктеста): с источником и assets.
    pub fn signals_range(&self, from: i64, to: i64) -> Result<Vec<SignalRangeRow>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT s.news_id, s.direction, s.confidence,
                    COALESCE(s.assets,''), n.published_at, n.source
             FROM sentiment s JOIN news n ON n.id = s.news_id
             WHERE s.kind='signal' AND s.direction IN ('long','short')
               AND s.parse_failure = 0
               AND n.published_at BETWEEN ?1 AND ?2
             ORDER BY n.published_at")?;
        let rows = st.query_map(params![from, to], |r| {
            Ok(SignalRangeRow {
                news_id: r.get(0)?, direction: r.get(1)?, confidence: r.get(2)?,
                assets: r.get(3)?, published_at: r.get(4)?, source: r.get(5)?,
            })
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Последние N свечей по возрастанию времени (для графика).
    pub fn candles_recent(&self, coin: &str, limit: u32) -> Result<Vec<(i64, f64, f64, f64, f64)>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT ts, o, h, l, c FROM (SELECT ts, o, h, l, c FROM candles
              WHERE coin=?1 ORDER BY ts DESC LIMIT ?2) ORDER BY ts")?;
        let rows = st.query_map(params![coin, limit], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Пополнение бумажного баланса (USDC, строкой — деньги не float).
    pub fn add_deposit(&self, amount: Decimal) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("INSERT INTO deposits (ts, amount) VALUES (?1,?2)",
                     params![now_ts(), fmt_dec(amount)])?;
        Ok(())
    }

    /// Сумма всех пополнений.
    pub fn deposits_sum(&self) -> Result<Decimal> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare("SELECT amount FROM deposits")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows.iter().map(|s| parse_dec(s)).sum())
    }

    /// Пиковое эквити за всю историю снапшотов (для просадки от пика).
    pub fn max_equity(&self) -> Result<Decimal> {
        self.max_equity_src("paper")
    }

    /// Пик по конкретной кривой (см. equity_at_or_before_src).
    pub fn max_equity_src(&self, source: &str) -> Result<Decimal> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT equity_usdc FROM equity_snapshots WHERE source = ?1")?;
        let rows = st.query_map(params![source], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows.iter().map(|s| parse_dec(s)).max().unwrap_or(Decimal::ZERO))
    }

    /// Серия побед подряд по последним закрытым сделкам (0 при последнем минусе).
    pub fn win_streak(&self) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT CAST(pnl_usdc AS REAL) FROM positions WHERE status='closed'
             ORDER BY closed_at DESC LIMIT 10")?;
        let pnls: Vec<f64> = st.query_map([], |r| r.get::<_, f64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut n = 0;
        for p in pnls { if p > 0.0 { n += 1; } else { break; } }
        Ok(n)
    }

    /// Сколько позиций открыто с ts (лимит сделок в день).
    pub fn positions_opened_since(&self, ts: i64) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row("SELECT COUNT(*) FROM positions WHERE opened_at >= ?1",
                          params![ts], |r| r.get(0))?)
    }

    /// Сводка «есть ли альфа»: средняя доходность в сторону сигнала по горизонтам.
    pub fn outcome_summary(&self) -> Result<OutcomeSummary> {
        let conn = self.conn.lock().unwrap();
        let row = conn.query_row(
            "SELECT COUNT(*),
                    COUNT(r1h), AVG(r1h), CAST(SUM(CASE WHEN r1h > 0 THEN 1 ELSE 0 END) AS REAL)/NULLIF(COUNT(r1h),0),
                    COUNT(r4h), AVG(r4h), CAST(SUM(CASE WHEN r4h > 0 THEN 1 ELSE 0 END) AS REAL)/NULLIF(COUNT(r4h),0),
                    COUNT(r24h), AVG(r24h), CAST(SUM(CASE WHEN r24h > 0 THEN 1 ELSE 0 END) AS REAL)/NULLIF(COUNT(r24h),0)
             FROM signal_outcomes", [], |r| {
            Ok(OutcomeSummary {
                signals: r.get(0)?,
                n1h: r.get(1)?, avg1h: r.get(2)?, hit1h: r.get(3)?,
                n4h: r.get(4)?, avg4h: r.get(5)?, hit4h: r.get(6)?,
                n24h: r.get(7)?, avg24h: r.get(8)?, hit24h: r.get(9)?,
            })
        })?;
        Ok(row)
    }
    pub fn trade_stats(&self) -> Result<TradeStats> {
        self.trade_stats_since(None)
    }

    /// Начало текущей venue-кривой: историческая бумага и переходные source='venue'
    /// не попадают в статистику современного hl_testnet/hl_mainnet журнала.
    pub fn venue_epoch_ts(&self, source: &str) -> Result<Option<i64>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT MIN(ts) FROM equity_snapshots WHERE source = ?1",
            params![source], |r| r.get(0)).optional()?)
    }

    /// Статистика с отсечением эпохи по opened_at. None = вся история
    /// (нужна бэктесту/аудиту); UI текущей venue вызывает с epoch timestamp.
    pub fn trade_stats_since(&self, since_ts: Option<i64>) -> Result<TradeStats> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT pnl_usdc, fees_usdc, funding_accrued
             FROM positions WHERE status='closed' AND opened_at >= ?1")?;
        let rows: Vec<(Decimal, Decimal, Decimal)> = st.query_map(params![since_ts.unwrap_or(0)],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|(p, f, u)| (parse_dec(&p),
                              f.map(|x| parse_dec(&x)).unwrap_or(Decimal::ZERO),
                              parse_dec(&u)))
            .collect();
        let total = rows.len() as i64;
        let wins = rows.iter().filter(|(p, _, _)| *p > Decimal::ZERO).count() as i64;
        let gross_profit: Decimal = rows.iter().filter(|(p, _, _)| *p > Decimal::ZERO).map(|(p, _, _)| *p).sum();
        let gross_loss: Decimal = rows.iter().filter(|(p, _, _)| *p < Decimal::ZERO).map(|(p, _, _)| *p).sum::<Decimal>().abs();
        // pnl_usdc уже хранит ПОСЛЕ комиссий и funding (см. close в paper).
        // funding_accrued знаковый как издержка: >0 заплатили, <0 получили.
        let net: Decimal = rows.iter().map(|(p, _, _)| *p).sum();
        let fees: Decimal = rows.iter().map(|(_, f, _)| *f).sum();
        let funding: Decimal = rows.iter().map(|(_, _, u)| *u).sum();
        let net_after_fees = net + funding;
        let gross = net + fees + funding;
        let avg = if total > 0 { net / Decimal::from(total) } else { Decimal::ZERO };
        let profit_factor = if gross_loss > Decimal::ZERO {
                Some(dec_f64(gross_profit / gross_loss))
            } else if gross_profit > Decimal::ZERO { Some(f64::INFINITY) } else { None };
        let win_rate = if total > 0 { Some(wins as f64 / total as f64 * 100.0) } else { None };
        Ok(TradeStats { total, wins, win_rate, profit_factor,
            net: dec_f64(net), net_after_fees: dec_f64(net_after_fees),
            fees: dec_f64(fees), funding: dec_f64(funding),
            gross: dec_f64(gross), avg: dec_f64(avg), since_ts })
    }

    pub fn close_position(&self, id: i64, close_price: Decimal, pnl: Decimal,
                          fees: Decimal, reason: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE positions SET status='closed', close_price=?1, pnl_usdc=?2,
             close_reason=?3, closed_at=?4, fees_usdc=?5 WHERE id=?6",
            params![fmt_dec(close_price), fmt_dec(pnl), reason, now_ts(), fmt_dec(fees), id],
        )?;
        Ok(())
    }

    pub fn closed_pnl_sum(&self) -> Result<Decimal> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT pnl_usdc FROM positions WHERE status='closed'")?;
        let rows = st.query_map([], |r| r.get::<_, Option<String>>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows.iter().flatten().map(|s| parse_dec(s)).sum())
    }

    pub fn insert_equity_snapshot(&self, equity: Decimal, pos_btc: Decimal, mark: Decimal, fng: Option<i64>) -> Result<()> {
        self.insert_equity_snapshot_src(equity, pos_btc, mark, fng, "paper")
    }

    /// source: 'paper' — виртуальная песочница; 'venue' — реальный счёт
    /// (ADR-0008). Кривые разделены, риск-гейты считаются по своей.
    pub fn insert_equity_snapshot_src(&self, equity: Decimal, pos_btc: Decimal,
                                      mark: Decimal, fng: Option<i64>, source: &str) -> Result<()> {
        self.insert_equity_snapshot_at(now_ts(), equity, pos_btc, mark, fng, source)
    }

    /// Явный ts — для тестов множественных точек в одну секунду
    /// (в проде REPLACE по PK ts и тик 20с, там ок).
    pub fn insert_equity_snapshot_at(&self, ts: i64, equity: Decimal, pos_btc: Decimal,
                                     mark: Decimal, fng: Option<i64>, source: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO equity_snapshots (ts, equity_usdc, position_btc, mark_price, fear_greed, source)
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![ts, fmt_dec(equity), fmt_dec(pos_btc), fmt_dec(mark), fng, source],
        )?;
        Ok(())
    }

    /// Кривая эквити для дашборда (прореженная: максимум ~600 точек).
    /// Только 'paper'-история; venue-эпоха — через real_equity (та же БД,
    /// другой источник правды), чтобы бумажные $11k не рисовались рядом
    /// с реальными $1.2k (0022).
    pub fn equity_history(&self) -> Result<Vec<(i64, f64)>> {
        let conn = self.conn.lock().unwrap();
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM equity_snapshots WHERE source='paper'", [], |r| r.get(0))?;
        let step = (total / 600).max(1);
        let mut st = conn.prepare(
            "SELECT ts, CAST(equity_usdc AS REAL) FROM equity_snapshots
             WHERE source='paper' AND (rowid % ?1) = 0 ORDER BY ts")?;
        let rows = st.query_map(params![step], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Снапшот эквити реального аккаунта HL (mainnet/testnet) — отдельно от
    /// бумажной equity_snapshots, чтобы истории не смешивались.
    pub fn insert_real_equity(&self, venue: &str, equity: Decimal) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO real_equity (ts, venue, equity_usdc) VALUES (?1,?2,?3)",
            params![now_ts(), venue, fmt_dec(equity)],
        )?;
        Ok(())
    }

    /// Депозит реального аккаунта (база PnL: пополнение ≠ доходность).
    pub fn add_real_deposit(&self, venue: &str, ts: i64, amount: Decimal) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("INSERT INTO real_deposits (ts, venue, amount_usdc) VALUES (?1,?2,?3)",
            params![ts, venue, fmt_dec(amount)])?;
        Ok(())
    }

    /// Сумма депозитов по аккаунту (0 — записей нет).
    pub fn real_deposits_sum(&self, venue: &str) -> Result<Decimal> {
        let conn = self.conn.lock().unwrap();
        let s: Option<f64> = conn.query_row(
            "SELECT SUM(CAST(amount_usdc AS REAL)) FROM real_deposits WHERE venue = ?1",
            params![venue], |r| r.get(0))?;
        Ok(s.map(trader_core::dec).unwrap_or(Decimal::ZERO))
    }

    /// Кривая реального эквити (прореженная: максимум ~600 точек).
    pub fn real_equity_history(&self, venue: &str) -> Result<Vec<(i64, f64)>> {
        let conn = self.conn.lock().unwrap();
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM real_equity WHERE venue = ?1", params![venue], |r| r.get(0))?;
        let step = (total / 600).max(1);
        let mut st = conn.prepare(
            "SELECT ts, CAST(equity_usdc AS REAL) FROM real_equity
             WHERE venue = ?1 AND (rowid % ?2) = 0 ORDER BY ts")?;
        let rows = st.query_map(params![venue, step], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn recent_positions(&self, limit: u32) -> Result<Vec<ClosedPositionRow>> {
        self.recent_positions_since(limit, None)
    }

    /// Последние закрытые позиции с отсечением эпохи по opened_at. UI текущей
    /// venue показывает только свою кривую; аудит может запросить всю историю.
    pub fn recent_positions_since(&self, limit: u32, since_ts: Option<i64>)
        -> Result<Vec<ClosedPositionRow>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT coin, side, entry_price, close_price, size_btc, pnl_usdc, close_reason, opened_at, closed_at
             FROM positions WHERE status='closed' AND opened_at >= ?1
             ORDER BY closed_at DESC LIMIT ?2")?;
        let rows = st.query_map(params![since_ts.unwrap_or(0), limit], |r| {
            Ok(ClosedPositionRow {
                coin: r.get(0)?, side: r.get(1)?, entry_price: r.get(2)?, close_price: r.get(3)?,
                size_btc: r.get(4)?, pnl_usdc: r.get(5)?, close_reason: r.get(6)?,
                opened_at: r.get(7)?, closed_at: r.get(8)?,
            })
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn recent_intents(&self, limit: u32) -> Result<Vec<IntentRow>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT i.id, i.action, i.reason, i.risk_verdict, i.created_at,
                    i.news_id, n.title, n.lang, s.title_ru
             FROM intents i
             LEFT JOIN news n ON n.id = i.news_id
             LEFT JOIN sentiment s ON s.news_id = i.news_id
             ORDER BY i.id DESC LIMIT ?1")?;
        let rows = st.query_map(params![limit], |r| {
            let news_id: i64 = r.get(5)?;
            let original: Option<String> = r.get(6)?;
            let lang: Option<String> = r.get(7)?;
            let title_ru: Option<String> = r.get(8)?;
            let mut reason: String = r.get(2)?;
            if lang.as_deref() != Some("ru") {
                if let Some(original) = original.filter(|t| !t.is_empty() && reason.contains(t)) {
                    // Даже при неудачном переводе не отдаём исходный EN/ZH-текст
                    // в карточке решения; на сам сигнал этот display-fallback не влияет.
                    let title = title_ru
                        .filter(|t| !t.trim().is_empty() && !trader_core::has_cjk(t))
                        .unwrap_or_else(|| format!("Новость #{news_id}: перевод недоступен"));
                    reason = reason.replace(&original, &title);
                }
            }
            Ok(IntentRow {
                id: r.get(0)?, action: r.get(1)?, reason,
                risk_verdict: r.get(3)?, created_at: r.get(4)?,
            })
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    // ---------- индикаторы (этап 2 hardening) ----------

    /// Последний снапшот индикаторов монеты (ATR/EMA/funding/vol/OI), одна
    /// строка на монету. funding — Option: «нет данных» пишется NULL, а не
    /// молчаливый 0 (ноль занижал бы издержки в гейте и глушил funding-фильтр).
    /// vol_spike — всплеск объёма последней закрытой 1h-свечи к медиане 24ч;
    /// oi — открытый интерес (для будущего OI-подтверждения).
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_indicator(&self, coin: &str, atr: f64, ema_fast: f64, ema_slow: f64,
                            funding: Option<f64>, vol_spike: Option<f64>,
                            oi: Option<f64>, oi_ref: Option<f64>,
                            oi_ref_ts: Option<i64>, oi_chg: Option<f64>) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO indicators (coin, ts, atr, ema_fast, ema_slow, funding,
                                     vol_spike, oi, oi_ref, oi_ref_ts, oi_chg)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(coin) DO UPDATE SET ts=?2, atr=?3, ema_fast=?4,
               ema_slow=?5, funding=?6, vol_spike=?7, oi=?8,
               oi_ref=?9, oi_ref_ts=?10, oi_chg=?11",
            params![coin, now_ts(), atr, ema_fast, ema_slow, funding,
                    vol_spike, oi, oi_ref, oi_ref_ts, oi_chg],
        )?;
        Ok(())
    }

    pub fn latest_indicator(&self, coin: &str) -> Result<Option<IndicatorRow>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT ts, atr, ema_fast, ema_slow, funding, vol_spike, oi,
                    oi_ref, oi_ref_ts, oi_chg
             FROM indicators WHERE coin=?1")?;
        let mut rows = st.query_map(params![coin], |r| {
            Ok(IndicatorRow {
                ts: r.get(0)?, atr: r.get(1)?, ema_fast: r.get(2)?,
                ema_slow: r.get(3)?, funding: r.get(4)?,
                vol_spike: r.get(5)?, oi: r.get(6)?,
                oi_ref: r.get(7)?, oi_ref_ts: r.get(8)?, oi_chg: r.get(9)?,
            })
        })?;
        Ok(rows.next().transpose()?)
    }

    /// Последний снапшот эквити = heartbeat paper-движка (тик 20с).
    pub fn latest_equity_ts(&self) -> Result<Option<i64>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare("SELECT MAX(ts) FROM equity_snapshots")?;
        let mut rows = st.query_map([], |r| r.get::<_, Option<i64>>(0))?;
        Ok(rows.next().transpose()?.flatten())
    }

    /// Красная линия: сбои разметки за последние 24 часа.
    pub fn parse_failures_24h(&self) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM sentiment WHERE parse_failure=1 AND created_at > ?1",
            params![now_ts() - 86400], |r| r.get(0))?)
    }

    /// Сырые heartbeat'ы источников (с fails) для мониторинга.
    pub fn source_health_rows(&self) -> Result<Vec<SourceHealthRow>> {
        let conn = self.conn.lock().unwrap();
        let mut st = conn.prepare(
            "SELECT source, last_poll, last_ok, last_added, fails FROM source_health ORDER BY source")?;
        let rows = st.query_map([], |r| {
            Ok(SourceHealthRow {
                source: r.get(0)?, last_poll: r.get(1)?, last_ok: r.get(2)?,
                last_added: r.get(3)?, fails: r.get(4)?,
            })
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
    pub fn recent_events(&self, limit: u32, level: Option<&str>) -> Result<Vec<EventRow>> {
        let conn = self.conn.lock().unwrap();
        let (sql, p) = match level {
            Some(l) => ("SELECT ts, level, component, message FROM events WHERE level=?2 ORDER BY ts DESC LIMIT ?1", Some(l)),
            None => ("SELECT ts, level, component, message FROM events ORDER BY ts DESC LIMIT ?1", None),
        };
        let mut st = conn.prepare(sql)?;
        let map = |r: &rusqlite::Row| Ok(EventRow {
            ts: r.get(0)?, level: r.get(1)?, component: r.get(2)?, message: r.get(3)?,
        });
        let rows = match p {
            Some(l) => st.query_map(params![limit, l], map)?.collect::<rusqlite::Result<Vec<_>>>()?,
            None => st.query_map(params![limit], map)?.collect::<rusqlite::Result<Vec<_>>>()?,
        };
        Ok(rows)
    }

    pub fn equity_history_full(&self) -> Result<Vec<(i64, f64, f64)>> {
        let conn = self.conn.lock().unwrap();
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM equity_snapshots WHERE source='paper'", [], |r| r.get(0))?;
        let step = (total / 600).max(1);
        let mut st = conn.prepare(
            "SELECT ts, CAST(equity_usdc AS REAL), CAST(mark_price AS REAL)
             FROM equity_snapshots WHERE source='paper' AND (rowid % ?1) = 0 ORDER BY ts")?;
        let rows = st.query_map(params![step], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

fn fmt_dec(v: Decimal) -> String { v.round_dp(8).to_string() }
/// Битая строка денег — не молчаливый 0: предупреждение в лог (иначе
/// повреждённая запись тихо превращалась бы в нулевую цену/размер).
fn parse_dec(s: &str) -> Decimal {
    s.parse().unwrap_or_else(|_| {
        tracing::warn!(value = s, "parse_dec: битое число в БД, подставлен 0");
        Decimal::ZERO
    })
}

#[derive(Debug)]
pub struct SignalRow {
    pub news_id: i64,
    pub direction: String,
    pub confidence: f64,
    pub title: String,
    pub published_at: i64,
    pub assets: String,
}

#[derive(Debug)]
pub struct PendingLimitRow {
    pub news_id: i64,
    pub coin: String,
    pub side: String,
    pub limit: Decimal,
    pub size: Decimal,
    pub stop: Decimal,
    pub tp: Decimal,
    pub expires: i64,
}

#[derive(Debug)]
pub struct ClassifiedRow {
    pub news_id: i64,
    pub title: String,
    pub summary: String,
    pub lang: String,
    pub source: String,
    pub direction: String,
    pub kind: String,
    pub confidence: f64,
}

#[derive(Debug)]
pub struct SignalRangeRow {
    pub news_id: i64,
    pub direction: String,
    pub confidence: f64,
    pub assets: String,
    pub published_at: i64,
    pub source: String,
}

#[derive(Debug)]
pub struct PositionRow {
    pub id: i64,
    pub opened_at: i64,
    pub coin: String,
    pub side: String,
    pub entry_price: Decimal,
    pub size_btc: Decimal,
    pub stop_price: Decimal,
    pub tp_price: Decimal,
    pub peak_price: Option<Decimal>,
    /// Накопленный funding (знаковый: >0 = мы заплатили). Вычитается из PnL
    /// при закрытии и из эквити на открытой (07.12).
    pub funding_accrued: Decimal,
}

#[derive(Debug, Serialize)]
pub struct ClosedPositionRow {
    pub coin: String,
    pub side: String,
    pub entry_price: String,
    pub close_price: Option<String>,
    pub size_btc: String,
    pub pnl_usdc: Option<String>,
    pub close_reason: Option<String>,
    pub opened_at: i64,
    pub closed_at: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct IntentRow {
    pub id: i64,
    pub action: String,
    pub reason: String,
    pub risk_verdict: String,
    pub created_at: i64,
}

#[derive(Debug, Serialize)]
pub struct IndicatorRow {
    pub ts: i64,
    pub atr: Option<f64>,
    pub ema_fast: Option<f64>,
    pub ema_slow: Option<f64>,
    pub funding: Option<f64>,
    pub vol_spike: Option<f64>,
    pub oi: Option<f64>,
    pub oi_ref: Option<f64>,
    pub oi_ref_ts: Option<i64>,
    pub oi_chg: Option<f64>,
}

#[derive(Debug)]
pub struct OutcomeRow {
    pub news_id: i64,
    pub coin: String,
    pub direction: String,
    pub t0: i64,
    pub price0: f64,
    pub r1h: Option<f64>,
    pub r4h: Option<f64>,
    pub r24h: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct TradeStats {
    pub total: i64,
    pub wins: i64,
    pub win_rate: Option<f64>,
    pub profit_factor: Option<f64>,
    /// PnL после комиссий и funding (так хранится positions.pnl_usdc).
    pub net: f64,
    /// PnL после комиссий, но до funding = net + funding_accrued.
    pub net_after_fees: f64,
    /// Сумма комиссий по закрытым сделкам.
    pub fees: f64,
    /// Funding как издержка: >0 заплатили, <0 получили. В net уже включён.
    pub funding: f64,
    /// PnL до комиссий и funding = net + fees + funding.
    pub gross: f64,
    pub avg: f64,
    /// Нижняя граница эпохи по opened_at; None = вся история аудита.
    pub since_ts: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct OutcomeSummary {
    pub signals: i64,
    pub n1h: i64,
    pub avg1h: Option<f64>,
    pub hit1h: Option<f64>,
    pub n4h: i64,
    pub avg4h: Option<f64>,
    pub hit4h: Option<f64>,
    pub n24h: i64,
    pub avg24h: Option<f64>,
    pub hit24h: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct EventRow {
    pub ts: i64,
    pub level: String,
    pub component: String,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct SourceHealthRow {
    pub source: String,
    pub last_poll: Option<i64>,
    pub last_ok: Option<i64>,
    pub last_added: i64,
    pub fails: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Регрессия 07.12: SUM(CAST(..AS REAL)) — это f64, а не String; чтение
    /// как String молча давало Err → deposits 0 → PnL считал пополнения
    /// доходом. Проверяем сумму на живой схеме.
    #[test]
    fn real_deposits_sum_reads_real_values() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        store.add_real_deposit("mainnet", 100, trader_core::dec(10.0)).unwrap();
        store.add_real_deposit("mainnet", 200, trader_core::dec(95.263158)).unwrap();
        store.add_real_deposit("testnet", 300, trader_core::dec(999.0)).unwrap();
        assert_eq!(store.real_deposits_sum("mainnet").unwrap(), trader_core::dec(105.263158));
        assert_eq!(store.real_deposits_sum("testnet").unwrap(), trader_core::dec(999.0));
        assert_eq!(store.real_deposits_sum("none").unwrap(), trader_core::Decimal::ZERO);
    }

    /// Регрессия инцидента 05.12.2026: Invalid column index при рассинхроне
    /// SQL SELECT и конструктора PositionRow. Ловим roundtrip'ом по реальной
    /// схеме в in-memory SQLite (все миграции 0001–0008).
    #[test]
    fn positions_roundtrip_full_row() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let d = trader_core::dec;
        let id = store.open_position("BTC", "short", d(50000.0), d(0.01), d(51500.0), d(47750.0)).unwrap();
        let v = store.get_open_positions().unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].coin, "BTC");
        assert_eq!(v[0].side, "short");
        assert_eq!(v[0].entry_price, d(50000.0));
        assert!(v[0].opened_at > 0, "opened_at должен читаться из SELECT");
        assert!(v[0].peak_price.is_none());

        // трейлинг обновляет пик и стоп
        store.update_trailing(id, d(48500.0), d(50000.0)).unwrap();
        let v = store.get_open_positions().unwrap();
        assert_eq!(v[0].peak_price, Some(d(48500.0)));
        assert_eq!(v[0].stop_price, d(50000.0));

        // funding < 0 = получили: он уже включён в net=20, но gross и
        // «после комиссий» обязаны сходиться с цепочкой gross − fees − funding.
        store.update_funding_accrued(id, d(-0.5)).unwrap();
        store.close_position(id, d(48000.0), d(20.0), d(0.441), "tp").unwrap();
        assert!(store.get_open_positions().unwrap().is_empty());
        let st = store.trade_stats().unwrap();
        assert_eq!(st.total, 1);
        assert_eq!(st.wins, 1);
        assert_eq!(st.net, 20.0);
        assert!((st.fees - 0.441).abs() < 1e-9);
        assert!((st.funding + 0.5).abs() < 1e-9);
        assert!((st.net_after_fees - 19.5).abs() < 1e-9);
        assert!((st.gross - 19.941).abs() < 1e-9);
    }

    #[test]
    fn trade_stats_are_scoped_to_venue_epoch() {
        // Регрессия 15.12: кран testnet $999, а дашборд показывал net $1176,
        // потому что в статистику попали сделки старой sqlite-бумаги.
        let store = Store::open(Path::new(":memory:")).unwrap();
        let d = trader_core::dec;
        let epoch = now_ts() - 100;
        store.insert_equity_snapshot_at(epoch, d(999.0), Decimal::ZERO,
            d(48000.0), None, "hl_testnet").unwrap();
        assert_eq!(store.venue_epoch_ts("hl_testnet").unwrap(), Some(epoch));

        let legacy = store.open_position("BTC", "long", d(48000.0), d(0.01),
            d(47000.0), d(50000.0)).unwrap();
        store.conn.lock().unwrap().execute(
            "UPDATE positions SET opened_at=?1 WHERE id=?2",
            params![epoch - 1, legacy]).unwrap();
        store.close_position(legacy, d(50000.0), d(100.0), d(1.0), "tp").unwrap();
        let current = store.open_position("BTC", "long", d(48000.0), d(0.01),
            d(47000.0), d(50000.0)).unwrap();
        store.close_position(current, d(49000.0), d(10.0), d(0.1), "tp").unwrap();

        let all = store.trade_stats().unwrap();
        assert_eq!(all.total, 2);
        assert_eq!(all.since_ts, None);
        let scoped = store.trade_stats_since(Some(epoch)).unwrap();
        assert_eq!(scoped.since_ts, Some(epoch));
        assert_eq!(scoped.total, 1);
        assert_eq!(scoped.net, 10.0);
        assert!((scoped.fees - 0.1).abs() < 1e-9);
        let rows = store.recent_positions_since(10, Some(epoch)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].pnl_usdc.as_deref(), Some("10"));
    }

    /// Журнал исходов: вставка, наступление сроков, замер.
    #[test]
    fn outcomes_lifecycle() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        store.insert_price(now_ts() - 3600, "BTC", "50000").unwrap();
        store.insert_outcome(1, "BTC", "short", 0.8, 50000.0, None).unwrap();
        // только что вставленный — сроки не наступили
        assert!(store.due_outcomes().unwrap().is_empty());
        store.set_outcome_return(1, "r1h", 1.5).unwrap();
        let sum = store.outcome_summary().unwrap();
        assert_eq!(sum.signals, 1);
        assert_eq!(sum.n1h, 1);
        assert_eq!(sum.avg1h, Some(1.5));
        assert_eq!(sum.hit1h, Some(1.0)); // hit только по заполненным
    }

    /// Ордера: идемпотентность по client_oid (повтор после таймаута — не дубль),
    /// смена статуса, филы. Схема — реальные миграции.
    #[test]
    fn orders_idempotent_by_cloid() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let news = trader_core::NewsItem {
            source: "t".into(), external_id: None, url: "u".into(),
            title: "заголовок".into(), summary: None, lang: "ru".into(),
            published_at: now_ts(),
        };
        store.insert_news(&news).unwrap();
        let nid: i64 = 1;
        let intent = store.insert_intent(nid, "open_long", "тест", "approved").unwrap();
        let id1 = store.insert_order(intent, "cloid-1", "hl_testnet", "buy", trader_core::dec(0.01), "sent").unwrap();
        let id2 = store.insert_order(intent, "cloid-1", "hl_testnet", "buy", trader_core::dec(0.01), "sent").unwrap();
        assert_eq!(id1, id2, "повтор с тем же client_oid не должен создавать дубль");
        store.set_order_status("cloid-1", "filled").unwrap();
        store.insert_fill(id1, trader_core::dec(50000.0), trader_core::dec(0.01), trader_core::dec(0.225)).unwrap();
    }

    /// Heartbeat (0021): upsert + чтение. Вотчдог меряет живость цикла, а
    /// не болтливость журнала (07.12: exec в равновесии молчал, health
    /// кричал «Exec молчит при открытых позициях» — ложная тревога).
    #[test]
    fn heartbeat_roundtrip() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        assert!(store.last_heartbeat("exec").unwrap().is_none());
        store.heartbeat("exec").unwrap();
        let t1 = store.last_heartbeat("exec").unwrap().unwrap();
        assert!(t1 > 0);
        // upsert: второй бит обновляет, а не падает на PK
        store.heartbeat("exec").unwrap();
        assert!(store.last_heartbeat("exec").unwrap().unwrap() >= t1);
        // компоненты независимы
        store.heartbeat("market").unwrap();
        assert!(store.last_heartbeat("other").unwrap().is_none());
    }

    /// Разделение кривых эквити по источнику (0022): пик бумажной эпохи
    /// не должен отравлять риск-гейты venue-эпохи и наоборот. Регрессия
    /// инцидента миграции 07.12: пик $11 397 бумаги vs эквити $1194 venue
    /// давал ложный «стоп просадки 30%» и блокировал входы.
    #[test]
    fn equity_curves_isolated_by_source() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let t0 = trader_core::now_ts();
        store.insert_equity_snapshot_at(t0, trader_core::dec(1000.0),
            trader_core::Decimal::ZERO, trader_core::dec(40000.0), None, "paper").unwrap();
        store.insert_equity_snapshot_at(t0 + 20, trader_core::dec(11397.0),
            trader_core::Decimal::ZERO, trader_core::dec(48000.0), None, "paper").unwrap();
        store.insert_equity_snapshot_at(t0 + 40, trader_core::dec(1194.0),
            trader_core::Decimal::ZERO, trader_core::dec(48130.0), None, "venue").unwrap();
        // пики по своим кривым
        assert_eq!(store.max_equity_src("paper").unwrap(), trader_core::dec(11397.0));
        assert_eq!(store.max_equity_src("venue").unwrap(), trader_core::dec(1194.0));
        // venue-кривая не видит бумажный пик: просадки нет
        let peak = store.max_equity_src("venue").unwrap();
        let cur = store.equity_at_or_before_src(t0 + 40, "venue").unwrap().unwrap();
        assert!(cur > peak * trader_core::dec(0.7), "venue не в просадке от бумажного пика");
        // свежие точки по своим кривым не смешиваются
        let p = store.equity_at_or_before_src(t0 + 40, "paper").unwrap().unwrap();
        assert_eq!(p, trader_core::dec(11397.0));
        // дневной стоп-предел venue — от своей базы, не от бумажной
        let ago = store.equity_at_or_before_src(t0 + 40 - 86400, "venue").unwrap();
        assert!(ago.is_none(), "у venue нет истории сутки назад — стоп-предел не срабатывает ложно");
    }

    /// ADL-подавление (0020): roundtrip и изоляция venue. Регрессия инцидента
    /// 07.12 — in-memory HashSet сбрасывался каждым рестартом exec: детектор
    /// спамил тем же critical, а зеркало перевыставляло подавленную монету.
    /// Блок обязан переживать «рестарт» (= новое подключение к той же БД).
    #[test]
    fn adl_suppression_persists_per_venue() {
        let path = std::env::temp_dir().join(format!("trader_adl_test_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let store = Store::open(&path).unwrap();
            store.set_adl_suppressed("hl_testnet", "BTC").unwrap();
            store.set_adl_suppressed("hl_mainnet", "ETH").unwrap();
            // идемпотентность: повторная вставка не падает и не дублирует
            store.set_adl_suppressed("hl_testnet", "BTC").unwrap();
            let t = store.adl_suppressed("hl_testnet").unwrap();
            assert!(t.contains("BTC") && !t.contains("ETH"));
            let m = store.adl_suppressed("hl_mainnet").unwrap();
            assert!(m.contains("ETH") && !m.contains("BTC"));
        }
        // «рестарт»: новое подключение — блок на месте, снятие работает
        {
            let store = Store::open(&path).unwrap();
            let t = store.adl_suppressed("hl_testnet").unwrap();
            assert!(t.contains("BTC"), "рестарт не должен снимать ADL-блок");
            store.clear_adl_suppressed("hl_testnet", "BTC").unwrap();
            assert!(store.adl_suppressed("hl_testnet").unwrap().is_empty());
            // mainnet-блок не пострадал
            assert!(store.adl_suppressed("hl_mainnet").unwrap().contains("ETH"));
        }
        let _ = std::fs::remove_file(&path);
    }

    /// Pending limit переживает рестарт и удаляется только явным решением.
    /// Это хранилище используется подтверждённой отменой на бирже перед delete.
    #[test]
    fn pending_limit_survives_reopen() {
        let path = std::env::temp_dir().join(format!("trader_pending_test_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let store = Store::open(&path).unwrap();
            store.save_pending_limit(77, "SOL", "long", trader_core::dec(60.15),
                trader_core::dec(17.08), trader_core::dec(58.34),
                trader_core::dec(62.85), 123456).unwrap();
        }
        {
            let store = Store::open(&path).unwrap();
            let rows = store.load_pending_limits().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].news_id, 77);
            assert_eq!(rows[0].size, trader_core::dec(17.08));
            store.delete_pending_limit(77).unwrap();
            assert!(store.load_pending_limits().unwrap().is_empty());
        }
        let _ = std::fs::remove_file(&path);
    }

    /// Миграция 0023: переводы сохраняются отдельно от исходных EN/ZH-полей.
    #[test]
    fn news_i18n_roundtrip() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        store.insert_news(&trader_core::NewsItem {
            source: "panews_zh".into(), external_id: None, url: "https://example.test/1".into(),
            title: "Capital B增持5枚比特币".into(), summary: Some("公司增持比特币".into()),
            lang: "zh".into(), published_at: now_ts(),
        }).unwrap();
        let id = store.unclassified_news(1).unwrap()[0].id;
        store.insert_sentiment(id, "local", "tier_s", false, "long", 0.65,
            "signal", r#"["BTC"]"#, "Рост резерва", false, 1, "v6-i18n",
            "Capital B купила 5 BTC", "Компания увеличила резерв").unwrap();
        let row = store.latest_news(1).unwrap().remove(0);
        assert_eq!(row.title, "Capital B增持5枚比特币");
        assert_eq!(row.summary.as_deref(), Some("公司增持比特币"));
        assert_eq!(row.title_ru.as_deref(), Some("Capital B купила 5 BTC"));
        assert_eq!(row.summary_ru.as_deref(), Some("Компания увеличила резерв"));

        // Решения для дашборда используют перевод, включая уже записанный reason.
        store.insert_intent(id, "open_long",
            "Capital B增持5枚比特币 (conf 0.65) BTC @ 47706.89", "approved").unwrap();
        let intents = store.recent_intents(1).unwrap();
        assert_eq!(intents[0].reason,
            "Capital B купила 5 BTC (conf 0.65) BTC @ 47706.89");
        assert!(!trader_core::has_cjk(&intents[0].reason));

        // CJK-копия вместо перевода не протекает: виден честный русский fallback.
        store.insert_sentiment(id, "local", "tier_s", false, "long", 0.65,
            "signal", r#"["BTC"]"#, "Рост резерва", false, 1, "v6-i18n",
            "仍然持有比特币", "").unwrap();
        store.insert_intent(id, "skip",
            "Capital B增持5枚比特币 (0.65), но новость старая", "vetoed: stale_signal").unwrap();
        let intents = store.recent_intents(1).unwrap();
        assert!(intents[0].reason.contains("перевод недоступен"));
        assert!(intents[0].reason.contains("но новость старая"));
        assert!(!trader_core::has_cjk(&intents[0].reason));
    }
}
