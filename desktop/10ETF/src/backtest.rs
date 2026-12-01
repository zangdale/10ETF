//! 组合定投回测，规则对齐 backtest.html。

use std::collections::{HashMap, HashSet};

use anyhow::{Result, anyhow};
use chrono::{Datelike, NaiveDate};

use crate::config::AppConfig;
use crate::data::{Etf, load_etfs, load_local_kline_bars};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Freq {
    Week,
    Month,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BtSpan {
    Ytd,
    Year1,
    Year3,
    All,
}

/// 与 backtest.html 的三个预设一致：均分定投、按当前市值、不定投。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BtPreset {
    Equal,
    Hold,
    NoDca,
}

#[derive(Clone)]
struct Alloc {
    code: String,
    initial: f64,
    amount: f64,
}

#[derive(Clone)]
pub struct BtResult {
    pub from: String,
    pub to: String,
    pub invested: f64,
    pub final_value: f64,
    pub pnl: f64,
    pub dividend: f64,
    pub profit: f64,
    pub total_return: f64,
    pub annual: f64,
    pub max_drawdown: f64,
    pub periods: usize,
    pub values: Vec<f64>,
    pub invested_series: Vec<f64>,
    pub return_series: Vec<f64>,
    pub div_series: Vec<f64>,
}

const DCA_TOTAL: f64 = 10_000.0;

pub fn run(cfg: &AppConfig, freq: Freq, span: BtSpan, preset: BtPreset) -> Result<BtResult> {
    let etfs = load_etfs(cfg)?;
    if etfs.is_empty() {
        return Err(anyhow!("没有 ETF"));
    }
    let mut maps: HashMap<String, HashMap<String, (f64, f64)>> = HashMap::new();
    for etf in &etfs {
        let bars = load_local_kline_bars(cfg, &etf.code).unwrap_or_default();
        let mut m = HashMap::new();
        for bar in bars {
            m.insert(bar.date.clone(), (bar.close, bar.dps));
        }
        if !m.is_empty() {
            maps.insert(etf.code.clone(), m);
        }
    }
    if maps.is_empty() {
        return Err(anyhow!("没有本地 K 线"));
    }
    let mut days: Vec<String> = maps
        .values()
        .flat_map(|m| m.keys().cloned())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    days.sort();
    let full_from = days.first().cloned().unwrap_or_default();
    let to = days.last().cloned().unwrap_or_default();
    let from = span_from(span, &full_from, &to);
    let days: Vec<String> = days.into_iter().filter(|d| d.as_str() >= from.as_str() && d.as_str() <= to.as_str()).collect();
    if days.is_empty() {
        return Err(anyhow!("所选区间没有 K 线"));
    }

    let alloc = build_alloc(cfg, &etfs, preset)?;
    let active: Vec<Etf> = etfs
        .iter()
        .filter(|e| alloc.iter().any(|a| a.code == e.code && (a.initial > 0.0 || a.amount > 0.0)))
        .cloned()
        .collect();
    if active.is_empty() {
        return Err(anyhow!("没有可回测的 ETF"));
    }

    let mut invest_days: HashMap<String, HashSet<String>> = HashMap::new();
    for etf in &active {
        let Some(row) = alloc.iter().find(|a| a.code == etf.code) else { continue };
        if row.amount <= 0.0 {
            continue;
        }
        let Some(map) = maps.get(&etf.code) else { continue };
        let etf_days: Vec<String> = days
            .iter()
            .filter(|d| map.get(*d).map(|(c, _)| *c > 0.0).unwrap_or(false))
            .cloned()
            .collect();
        invest_days.insert(etf.code.clone(), dca_dates(&from, &to, freq, &etf_days));
    }

    simulate(&active, &maps, &days, &invest_days, &alloc, &from, &to)
}

fn build_alloc(cfg: &AppConfig, etfs: &[Etf], preset: BtPreset) -> Result<Vec<Alloc>> {
    let n = etfs.len().max(1) as f64;
    match preset {
        BtPreset::Equal => Ok(etfs
            .iter()
            .map(|e| Alloc {
                code: e.code.clone(),
                initial: 0.0,
                amount: (DCA_TOTAL / n).round(),
            })
            .collect()),
        BtPreset::Hold | BtPreset::NoDca => {
            let snap = crate::hold::load_snapshot(cfg)?;
            let sum: f64 = snap.items.iter().map(|it| it.market_value).sum();
            if sum <= 0.0 {
                return Err(anyhow!("当前持仓市值为 0"));
            }
            Ok(etfs
                .iter()
                .map(|e| {
                    let mv = snap
                        .items
                        .iter()
                        .find(|it| it.code == e.code)
                        .map(|it| it.market_value)
                        .unwrap_or(0.0);
                    let amount = if preset == BtPreset::NoDca || mv <= 0.0 {
                        0.0
                    } else {
                        (DCA_TOTAL * (mv / sum)).round()
                    };
                    Alloc {
                        code: e.code.clone(),
                        initial: if mv > 0.0 { mv.round() } else { 0.0 },
                        amount,
                    }
                })
                .collect())
        }
    }
}

fn span_from(span: BtSpan, full_from: &str, to: &str) -> String {
    let Ok(end) = NaiveDate::parse_from_str(to, "%Y-%m-%d") else {
        return full_from.to_string();
    };
    let start = match span {
        BtSpan::All => return full_from.to_string(),
        BtSpan::Ytd => NaiveDate::from_ymd_opt(end.year(), 1, 1).unwrap_or(end),
        BtSpan::Year1 => end.checked_sub_signed(chrono::Duration::days(365)).unwrap_or(end),
        BtSpan::Year3 => end.checked_sub_signed(chrono::Duration::days(365 * 3)).unwrap_or(end),
    };
    let from = start.format("%Y-%m-%d").to_string();
    if from.as_str() < full_from { full_from.to_string() } else { from }
}

fn simulate(
    etfs: &[Etf],
    maps: &HashMap<String, HashMap<String, (f64, f64)>>,
    days: &[String],
    invest_days: &HashMap<String, HashSet<String>>,
    alloc: &[Alloc],
    from: &str,
    to: &str,
) -> Result<BtResult> {
    let mut shares: HashMap<String, f64> = HashMap::new();
    let mut last_close: HashMap<String, f64> = HashMap::new();
    let mut pending: HashMap<String, f64> = alloc.iter().map(|a| (a.code.clone(), a.initial)).collect();
    let amount_of = |code: &str| alloc.iter().find(|a| a.code == code).map(|a| a.amount).unwrap_or(0.0);
    let mut invested = 0.0;
    let mut dividend = 0.0;
    let mut periods = 0usize;
    let mut values = Vec::new();
    let mut invested_series = Vec::new();
    let mut div_series = Vec::new();

    for day in days {
        for etf in etfs {
            let Some(&(close, dps)) = maps.get(&etf.code).and_then(|m| m.get(day)) else {
                continue;
            };
            let held = shares.get(&etf.code).copied().unwrap_or(0.0);
            if dps > 0.0 && held > 0.0 {
                dividend += held * dps;
            }
            if close > 0.0 {
                last_close.insert(etf.code.clone(), close);
            }
            let init = pending.get(&etf.code).copied().unwrap_or(0.0);
            if init > 0.0 && close > 0.0 {
                *shares.entry(etf.code.clone()).or_insert(0.0) += init / close;
                invested += init;
                pending.insert(etf.code.clone(), 0.0);
            }
            let amount = amount_of(&etf.code);
            let due = invest_days.get(&etf.code).map(|s| s.contains(day)).unwrap_or(false);
            if due && close > 0.0 && amount > 0.0 {
                *shares.entry(etf.code.clone()).or_insert(0.0) += amount / close;
                invested += amount;
                periods += 1;
            }
        }
        let mut total = 0.0;
        for etf in etfs {
            let px = last_close.get(&etf.code).copied().unwrap_or(0.0);
            let sh = shares.get(&etf.code).copied().unwrap_or(0.0);
            total += sh * px;
        }
        values.push(total);
        invested_series.push(invested);
        div_series.push(dividend);
    }

    let returns: Vec<f64> = values
        .iter()
        .zip(invested_series.iter())
        .map(|(v, inv)| if *inv > 0.0 { (v - inv) / inv * 100.0 } else { 0.0 })
        .collect();
    let final_value = values.last().copied().unwrap_or(0.0);
    let pnl = final_value - invested;
    let total_return = if invested > 0.0 { pnl / invested * 100.0 } else { 0.0 };
    let day_span = day_span(from, to).max(1);
    let annual = annualized(total_return, day_span);
    let drawdown = max_drawdown(&values);
    let (values, invested_series, return_series, div_series) =
        downsample4(&values, &invested_series, &returns, &div_series, 240);
    Ok(BtResult {
        from: from.to_string(),
        to: to.to_string(),
        invested,
        final_value,
        pnl,
        dividend,
        profit: pnl + dividend,
        total_return,
        annual,
        max_drawdown: drawdown,
        periods,
        values,
        invested_series,
        return_series,
        div_series,
    })
}

fn dca_dates(from: &str, to: &str, freq: Freq, trading: &[String]) -> HashSet<String> {
    let Some(mut cur) = NaiveDate::parse_from_str(from, "%Y-%m-%d").ok() else {
        return HashSet::new();
    };
    let Some(end) = NaiveDate::parse_from_str(to, "%Y-%m-%d").ok() else {
        return HashSet::new();
    };
    let mut out = HashSet::new();
    while cur <= end {
        let day = cur.format("%Y-%m-%d").to_string();
        if let Some(exec) = trading.iter().find(|d| d.as_str() >= day.as_str()) {
            if exec.as_str() <= to {
                out.insert(exec.clone());
            }
        }
        cur = match freq {
            Freq::Week => cur + chrono::Duration::days(7),
            Freq::Month => add_months(cur, 1),
        };
    }
    out
}

fn add_months(date: NaiveDate, months: i32) -> NaiveDate {
    let mut y = date.year();
    let mut m = date.month() as i32 + months;
    while m > 12 {
        y += 1;
        m -= 12;
    }
    while m < 1 {
        y -= 1;
        m += 12;
    }
    let day = date.day().min(days_in_month(y, m as u32));
    NaiveDate::from_ymd_opt(y, m as u32, day).unwrap_or(date)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    NaiveDate::from_ymd_opt(ny, nm, 1)
        .and_then(|d| d.pred_opt())
        .map(|d| d.day())
        .unwrap_or(28)
}

fn day_span(from: &str, to: &str) -> i64 {
    let Ok(a) = NaiveDate::parse_from_str(from, "%Y-%m-%d") else { return 1 };
    let Ok(b) = NaiveDate::parse_from_str(to, "%Y-%m-%d") else { return 1 };
    (b - a).num_days()
}

fn annualized(total_return_pct: f64, days: i64) -> f64 {
    if days <= 0 {
        return 0.0;
    }
    let r = total_return_pct / 100.0;
    ((1.0 + r).powf(365.0 / days as f64) - 1.0) * 100.0
}

fn max_drawdown(values: &[f64]) -> f64 {
    let mut peak = f64::NEG_INFINITY;
    let mut max_dd = 0.0_f64;
    for v in values {
        if *v > peak {
            peak = *v;
        }
        if peak > 0.0 {
            max_dd = max_dd.max((peak - v) / peak);
        }
    }
    max_dd * 100.0
}

fn downsample4(
    a: &[f64],
    b: &[f64],
    c: &[f64],
    d: &[f64],
    max_points: usize,
) -> (Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>) {
    if a.len() <= max_points || max_points < 2 {
        return (a.to_vec(), b.to_vec(), c.to_vec(), d.to_vec());
    }
    let last = a.len() - 1;
    let pick = |src: &[f64]| {
        (0..max_points)
            .map(|i| src.get(i * last / (max_points - 1)).copied().unwrap_or(0.0))
            .collect()
    };
    (pick(a), pick(b), pick(c), pick(d))
}
