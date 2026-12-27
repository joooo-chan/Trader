//! backtest: реплей стратегии по архиву сигналов и 1h-свечам из SQLite.
//!
//! Честные ограничения (печатаются в отчёте):
//! - Гранулярность — часовая свеча: внутри свечи порядок high/low неизвестен.
//!   Консервативно: если свеча задевает и стоп, и тейк — считается стоп.
//!   Трейлинг обновляется ПОСЛЕ проверки стопа (следующая свеча — новый стоп).
//! - Вход — по close свечи, в которую попал момент (сигнал + entry_delay).
//! - funding и vol_spike исторически неизвестны (пишутся с миграции 0015
//!   только вперёд) — фильтры funding/подтверждения в реплее не участвуют.
//! - Архив сигналов начинается 04.12.2026 (старт сбора) и растёт ежедневно.
//!
//! Логика входа/выхода/трейлинга — те же чистые функции, что у живого
//! движка (trailing_update, apply_slippage, exit_price, cost_gate_passes):
//! бэктест не может разойтись с боевым кодом, иначе он врёт.

use anyhow::Result;
use std::collections::HashMap;
use trader_core::{dec, dec_f64, Decimal};
use trader_store::Store;

use crate::{apply_slippage, cost_gate_passes, exit_price, pick_coin, trailing_update, TAKER_FEE};

#[derive(Debug, Clone)]
pub struct BtConfig {
    pub start_equity: f64,
    pub risk_pct: f64,
    pub stop_pct: f64,
    pub atr_mult: f64,
    pub rr: f64,
    pub min_conf: f64,
    pub trend_filter: bool,
    pub entry_delay_secs: i64,
    pub slippage_bps: f64,
    pub max_positions: usize,
    pub max_per_coin: usize,
    pub trail_activate_r: f64,
    pub cost_gate_mult: f64,
    pub max_trades_per_day: i64,
}

impl Default for BtConfig {
    fn default() -> Self {
        Self {
            start_equity: 1000.0, risk_pct: 2.0, stop_pct: 3.0, atr_mult: 1.5,
            rr: 1.5, min_conf: 0.6, trend_filter: true, entry_delay_secs: 300,
            slippage_bps: 2.0, max_positions: 5, max_per_coin: 2,
            trail_activate_r: 1.0, cost_gate_mult: 3.0, max_trades_per_day: 10,
        }
    }
}

#[derive(Debug)]
pub struct BtTrade {
    pub news_id: i64,
    pub source: String,
    pub conf: f64,
    pub coin: String,
    pub side: String,
    pub entry_ts: i64,
    pub entry: f64,
    pub exit_ts: i64,
    pub exit: f64,
    pub pnl: f64,
    pub reason: &'static str,
}

// деньги внутри движка — Decimal; в отчёт (BtTrade) уходят f64 на границе

#[derive(Debug, Default)]
pub struct BtReport {
    pub trades: Vec<BtTrade>,
    pub vetoes: HashMap<&'static str, usize>,
    pub final_equity: f64,
    pub max_drawdown_pct: f64,
}

impl BtReport {
    pub fn net(&self) -> f64 { self.trades.iter().map(|t| t.pnl).sum() }
    pub fn wins(&self) -> usize { self.trades.iter().filter(|t| t.pnl > 0.0).count() }
    pub fn profit_factor(&self) -> Option<f64> {
        let gp: f64 = self.trades.iter().filter(|t| t.pnl > 0.0).map(|t| t.pnl).sum();
        let gl: f64 = self.trades.iter().filter(|t| t.pnl < 0.0).map(|t| t.pnl).sum::<f64>().abs();
        if gl > 0.0 { Some(gp / gl) } else if gp > 0.0 { Some(f64::INFINITY) } else { None }
    }
}

struct OpenPos {
    news_id: i64,
    source: String,
    conf: f64,
    coin_idx: usize,
    side: &'static str,
    entry_ts: i64,
    entry: Decimal,
    size: Decimal,
    stop: Decimal,
    tp: Decimal,
    peak: Option<Decimal>,
}

struct CoinData {
    candles: Vec<(i64, f64, f64, f64, f64)>, // ts,o,h,l,c
    atr: Vec<Option<f64>>,
    ema_fast: Vec<f64>,
    ema_slow: Vec<f64>,
}

fn ema_series(values: &[f64], period: usize) -> Vec<f64> {
    let k = 2.0 / (period as f64 + 1.0);
    let mut out = Vec::with_capacity(values.len());
    let mut e = *values.first().unwrap_or(&0.0);
    for (i, v) in values.iter().enumerate() {
        e = if i == 0 { *v } else { v * k + e * (1.0 - k) };
        out.push(e);
    }
    out
}

fn atr_series(c: &[(i64, f64, f64, f64, f64)], period: usize) -> Vec<Option<f64>> {
    let mut out = Vec::with_capacity(c.len());
    let mut trs: Vec<f64> = Vec::new();
    for i in 0..c.len() {
        if i == 0 { out.push(None); continue; }
        let tr = (c[i].2 - c[i].3)
            .max((c[i].2 - c[i - 1].4).abs())
            .max((c[i].3 - c[i - 1].4).abs());
        trs.push(tr);
        out.push(if trs.len() >= period {
            Some(trs[trs.len() - period..].iter().sum::<f64>() / period as f64)
        } else { None });
    }
    out
}

/// Главный реплей. from/to — окно сигналов (unix).
pub fn run_backtest(store: &Store, cfg: &BtConfig, from: i64, to: i64,
                    coins: &[String]) -> Result<BtReport> {
    // данные
    let mut data: Vec<CoinData> = Vec::new();
    for coin in coins {
        let candles = store.candles_all(coin)?;
        let closes: Vec<f64> = candles.iter().map(|c| c.4).collect();
        data.push(CoinData {
            atr: atr_series(&candles, 14),
            ema_fast: ema_series(&closes, 50),
            ema_slow: ema_series(&closes, 200),
            candles,
        });
    }
    let signals = store.signals_range(from, to)?;

    let mut rep = BtReport { final_equity: cfg.start_equity, ..Default::default() }; // f64-отчёт
    let mut veto = |rep: &mut BtReport, k: &'static str| *rep.vetoes.entry(k).or_default() += 1;

    // сигналы раскладываем по монетам заранее; неподдержанные активы — veto
    let mut sig_by_coin: Vec<Vec<trader_store::SignalRangeRow>> =
        (0..coins.len()).map(|_| Vec::new()).collect();
    for s in signals {
        match pick_coin(&s.assets, coins) {
            Some(c) => {
                let idx = coins.iter().position(|x| x == c).unwrap();
                sig_by_coin[idx].push(s);
            }
            None => veto(&mut rep, "asset_not_allowed"),
        }
    }
    let mut sig_i = vec![0usize; coins.len()];

    // единая хронология свечей всех монет
    let mut timeline: Vec<(i64, usize, usize)> = Vec::new(); // (ts, coin_idx, candle_idx)
    for (ci, d) in data.iter().enumerate() {
        for (i, c) in d.candles.iter().enumerate() {
            if c.0 >= from - 86_400 && c.0 <= to + 86_400 {
                timeline.push((c.0, ci, i));
            }
        }
    }
    timeline.sort();

    let mut equity = dec(cfg.start_equity); // реализованное
    let mut open: Vec<OpenPos> = Vec::new();
    let mut opened_ts: Vec<i64> = Vec::new();
    let mut peak_equity = dec(cfg.start_equity);

    for &(ts, ci, i) in &timeline {
        let coin = &coins[ci];
        let c = data[ci].candles[i];
        let (o, h, l, cl) = (c.1, c.2, c.3, c.4);

        // 1) ведение открытых позиций этой монеты
        let mut j = 0;
        while j < open.len() {
            if open[j].coin_idx != ci { j += 1; continue; }
            let p = &open[j];
            let (hd, ld, od) = (dec(h), dec(l), dec(o));
            let (hit_stop, hit_tp) = if p.side == "long" {
                (ld <= p.stop, hd >= p.tp)
            } else {
                (hd >= p.stop, ld <= p.tp)
            };
            if hit_stop || hit_tp {
                // консервативно: обе границы в одной свече → стоп
                let reason: &'static str = if hit_stop { "stop" } else { "tp" };
                let p = open.remove(j);
                let raw = if hit_stop {
                    // гэп через стоп: открытие хуже стопа → по открытию
                    if p.side == "long" { od.min(p.stop) } else { od.max(p.stop) }
                } else {
                    exit_price(p.side, if p.side == "long" { hd } else { ld }, p.tp, true)
                };
                let exit = apply_slippage(raw, p.side == "long", false, cfg.slippage_bps);
                let pnl_raw = if p.side == "long" { (exit - p.entry) * p.size }
                              else { (p.entry - exit) * p.size };
                let fees = (p.entry + exit) * p.size * dec(TAKER_FEE);
                let pnl = pnl_raw - fees;
                equity += pnl;
                rep.trades.push(BtTrade {
                    news_id: p.news_id, source: p.source, conf: p.conf,
                    coin: coin.clone(), side: p.side.to_string(),
                    entry_ts: p.entry_ts, entry: dec_f64(p.entry), exit_ts: ts,
                    exit: dec_f64(exit), pnl: dec_f64(pnl), reason,
                });
            } else {
                // трейлинг — после проверки стопа, со следующей свечи новый стоп
                let mark_extreme = if p.side == "long" { hd } else { ld };
                if let Some((np, ns)) = trailing_update(
                    p.side, p.entry, p.stop, p.tp, p.peak, mark_extreme,
                    cfg.rr, cfg.trail_activate_r)
                {
                    let p = &mut open[j];
                    p.peak = Some(np);
                    p.stop = ns;
                }
                j += 1;
            }
        }

        // 2) сигналы этой монеты, чьё окно входа попало в эту свечу
        while sig_i[ci] < sig_by_coin[ci].len() {
            let entry_ts = sig_by_coin[ci][sig_i[ci]].published_at + cfg.entry_delay_secs;
            if entry_ts >= ts + 3600 { break; }
            let s = &sig_by_coin[ci][sig_i[ci]];
            sig_i[ci] += 1;
            if entry_ts < ts { continue; } // окно прошло до начала данных
            if s.confidence < cfg.min_conf { veto(&mut rep, "min_conf"); continue; }

            // дневной лимит
            let day_ago = ts - 86_400;
            if opened_ts.iter().filter(|t| **t >= day_ago).count() as i64
                >= cfg.max_trades_per_day {
                veto(&mut rep, "max_trades_day"); continue;
            }
            // лимиты портфеля
            if open.len() >= cfg.max_positions { veto(&mut rep, "max_positions"); continue; }
            if open.iter().filter(|p| p.coin_idx == ci).count() >= cfg.max_per_coin {
                veto(&mut rep, "max_per_coin"); continue;
            }
            // тренд-фильтр по EMA на этой свече (нужен прогрев 200 свечей)
            if cfg.trend_filter && i >= 200 {
                let (ef, es) = (data[ci].ema_fast[i], data[ci].ema_slow[i]);
                if s.direction == "long" && ef < es { veto(&mut rep, "trend_down"); continue; }
                if s.direction == "short" && ef > es { veto(&mut rep, "trend_up"); continue; }
            }
            // стоп-дистанция: ATR или fallback
            let stop_dist = match data[ci].atr[i] {
                Some(a) if a > 0.0 => dec(a * cfg.atr_mult),
                _ => dec(cl) * dec(cfg.stop_pct) / Decimal::from(100),
            };
            let is_long = s.direction == "long";
            let entry = apply_slippage(dec(cl), is_long, true, cfg.slippage_bps);
            let (stop, tp) = if is_long {
                (entry - stop_dist, entry + stop_dist * dec(cfg.rr))
            } else {
                (entry + stop_dist, entry - stop_dist * dec(cfg.rr))
            };
            // комиссионный гейт (funding исторически неизвестен → 0)
            let move_pct = dec_f64((tp - entry).abs() / entry);
            let hold_h = if data[ci].atr[i].is_some() { (cfg.atr_mult * cfg.rr).clamp(1.0, 72.0) } else { 6.0 };
            if !cost_gate_passes(move_pct, 0.0, hold_h, cfg.slippage_bps, cfg.cost_gate_mult) {
                veto(&mut rep, "cost_gate"); continue;
            }
            // сайзинг от реализованного + нереализованного по close
            let mut unreal = Decimal::ZERO;
            for p in &open {
                let pc = data[p.coin_idx].candles[i.min(data[p.coin_idx].candles.len() - 1)].4;
                let pcd = dec(pc);
                unreal += if p.side == "long" { (pcd - p.entry) * p.size } else { (p.entry - pcd) * p.size };
            }
            let current_eq = equity + unreal;
            let mut size = current_eq * dec(cfg.risk_pct) / Decimal::from(100) / stop_dist;
            let open_notional: Decimal = open.iter().map(|p| {
                let pc = data[p.coin_idx].candles[i.min(data[p.coin_idx].candles.len() - 1)].4;
                dec(pc) * p.size
            }).sum();
            let left = current_eq * Decimal::from(2) - open_notional;
            if left < dec(10.0) { veto(&mut rep, "exposure_cap"); continue; }
            if size * entry > left { size = left / entry; }
            if size * entry < dec(10.0) { veto(&mut rep, "min_size"); continue; }

            open.push(OpenPos {
                news_id: s.news_id, source: s.source.clone(), conf: s.confidence,
                coin_idx: ci, side: if is_long { "long" } else { "short" },
                entry_ts, entry, size, stop, tp, peak: None,
            });
            opened_ts.push(ts);
        }

        // кривая для просадки (реализованное + нереализованное по close)
        let mut unreal = Decimal::ZERO;
        for p in &open {
            let pc = data[p.coin_idx].candles[i.min(data[p.coin_idx].candles.len() - 1)].4;
            let pcd = dec(pc);
            unreal += if p.side == "long" { (pcd - p.entry) * p.size } else { (p.entry - pcd) * p.size };
        }
        let eq = equity + unreal;
        if eq > peak_equity { peak_equity = eq; }
        let dd = dec_f64((peak_equity - eq) / peak_equity * Decimal::from(100));
        if dd > rep.max_drawdown_pct { rep.max_drawdown_pct = dd; }
    }

    // форс-закрытие хвоста по последней свече
    for p in open.drain(..) {
        let d = &data[p.coin_idx];
        let last = dec(d.candles.last().map(|c| c.4).unwrap_or(dec_f64(p.entry)));
        let exit = apply_slippage(last, p.side == "long", false, cfg.slippage_bps);
        let pnl_raw = if p.side == "long" { (exit - p.entry) * p.size } else { (p.entry - exit) * p.size };
        let fees = (p.entry + exit) * p.size * dec(TAKER_FEE);
        let pnl = pnl_raw - fees;
        equity += pnl;
        rep.trades.push(BtTrade {
            news_id: p.news_id, source: p.source, conf: p.conf,
            coin: coins[p.coin_idx].clone(), side: p.side.to_string(),
            entry_ts: p.entry_ts, entry: dec_f64(p.entry),
            exit_ts: d.candles.last().map(|c| c.0).unwrap_or(p.entry_ts),
            exit: dec_f64(exit), pnl: dec_f64(pnl), reason: "eod",
        });
    }
    rep.final_equity = dec_f64(equity);
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use trader_core::{now_ts, NewsItem};

    /// Свечной ряд: плоские 210 свечей по 100, потом импульс вверх.
    fn seed(store: &Store, coin: &str, base_ts: i64, path: &[(f64, f64, f64, f64)]) {
        for (i, c) in path.iter().enumerate() {
            store.upsert_candle(coin, base_ts + i as i64 * 3600, c.0, c.1, c.2, c.3).unwrap();
        }
    }

    fn add_signal(store: &Store, published: i64, dir: &str, conf: f64) -> i64 {
        let news = NewsItem {
            source: "test".into(), external_id: None,
            url: format!("u{published}"), title: format!("t{published}"),
            summary: None, lang: "en".into(), published_at: published,
        };
        store.insert_news(&news).unwrap();
        let id: i64 = 1 + published % 1_000_000; // не используется, id из БД
        let _ = id;
        let nid = store.unclassified_news(1).unwrap()[0].id;
        store.insert_sentiment(nid, "m", "tier_s", false, dir, conf, "signal",
                               r#"["BTC"]"#, "r", false, 1, "v4", "", "").unwrap();
        nid
    }

    #[test]
    fn long_hits_tp_on_replay() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let t0 = 1_700_000_000i64;
        // 210 ровных свечей (прогрев EMA/ATR), затем рост
        let mut path: Vec<(f64, f64, f64, f64)> = (0..210)
            .map(|_| (100.0, 100.5, 99.5, 100.0)).collect();
        let sig_ts = t0 + 210 * 3600;
        // свеча входа (сигнал+300с попадает в неё): close 100
        path.push((100.0, 100.5, 99.5, 100.0));
        // следующие: рост до тейка (ATR мал → стоп узкий, тейк ~+1.5*ATR*1.5)
        for k in 1..10 {
            let b = 100.0 + k as f64 * 0.6;
            path.push((b, b + 0.7, b - 0.1, b + 0.6));
        }
        seed(&store, "BTC", t0, &path);
        add_signal(&store, sig_ts + 100, "long", 0.8);
        let cfg = BtConfig { trend_filter: false, ..Default::default() };
        let rep = run_backtest(&store, &cfg, t0, t0 + 300 * 3600, &["BTC".to_string()]).unwrap();
        assert_eq!(rep.trades.len(), 1, "одна сделка: {:?}", rep.vetoes);
        let t = &rep.trades[0];
        assert_eq!(t.reason, "tp");
        assert!(t.pnl > 0.0);
        // кламп: выход не выше тейка с проскальзыванием
        assert!(t.exit <= t.entry + (t.entry * 0.03) * 2.0);
    }

    #[test]
    fn short_stopped_on_rally() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let t0 = 1_700_000_000i64;
        let mut path: Vec<(f64, f64, f64, f64)> = (0..210)
            .map(|_| (100.0, 100.5, 99.5, 100.0)).collect();
        let sig_ts = t0 + 210 * 3600;
        path.push((100.0, 100.5, 99.5, 100.0));
        // ралли против шорта
        for k in 1..10 {
            let b = 100.0 + k as f64 * 0.8;
            path.push((b, b + 0.5, b - 0.3, b + 0.4));
        }
        seed(&store, "BTC", t0, &path);
        add_signal(&store, sig_ts + 100, "short", 0.8);
        let cfg = BtConfig { trend_filter: false, ..Default::default() };
        let rep = run_backtest(&store, &cfg, t0, t0 + 300 * 3600, &["BTC".to_string()]).unwrap();
        assert_eq!(rep.trades.len(), 1);
        assert_eq!(rep.trades[0].reason, "stop");
        assert!(rep.trades[0].pnl < 0.0);
    }

    #[test]
    fn min_conf_vetoes() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let t0 = 1_700_000_000i64;
        let path: Vec<(f64, f64, f64, f64)> = (0..220)
            .map(|_| (100.0, 100.5, 99.5, 100.0)).collect();
        seed(&store, "BTC", t0, &path);
        add_signal(&store, t0 + 215 * 3600, "long", 0.5);
        let cfg = BtConfig { min_conf: 0.6, trend_filter: false, ..Default::default() };
        let rep = run_backtest(&store, &cfg, t0, t0 + 300 * 3600, &["BTC".to_string()]).unwrap();
        assert!(rep.trades.is_empty());
        assert_eq!(rep.vetoes.get("min_conf"), Some(&1));
        let _ = now_ts();
    }
}
