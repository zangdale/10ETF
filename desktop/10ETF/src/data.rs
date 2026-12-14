//! 本地 ETF 列表、持仓与 K 线加载（对齐 Go tray）。

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;

use crate::config::AppConfig;

#[derive(Debug, Clone)]
pub struct Etf {
    pub code: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct KlineBar {
    pub date: String,
    #[allow(dead_code)]
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    #[allow(dead_code)]
    pub dps: f64,
}

#[derive(Deserialize)]
struct InfoFile {
    items: Vec<InfoItem>,
}

#[derive(Deserialize)]
struct InfoItem {
    code: String,
    name: String,
}

#[derive(Deserialize)]
struct KlineFile {
    items: Vec<KlineItem>,
}

#[derive(Deserialize)]
struct KlineItem {
    date: String,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    #[serde(default)]
    dps: f64,
}

pub fn load_etfs(cfg: &AppConfig) -> Result<Vec<Etf>> {
    let path = cfg.kline_info();
    let text = fs::read_to_string(&path).with_context(|| format!("读取 {}", path.display()))?;
    let data: InfoFile = serde_json::from_str(&text)?;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for it in data.items {
        let code = it.code.trim().to_string();
        if code.is_empty() || !seen.insert(code.clone()) {
            continue;
        }
        let name = {
            let n = it.name.trim();
            if n.is_empty() {
                code.clone()
            } else {
                n.to_string()
            }
        };
        out.push(Etf { code, name });
    }
    if out.is_empty() {
        return Err(anyhow!("kline/info.json 里没有 ETF"));
    }
    Ok(out)
}

pub fn load_local_kline_bars(cfg: &AppConfig, code: &str) -> Result<Vec<KlineBar>> {
    let dir = &cfg.kline_dir;
    if !dir.is_dir() {
        return Err(anyhow!("kline 目录不存在: {}", dir.display()));
    }
    let mut all = Vec::new();
    for ent in fs::read_dir(dir)? {
        let ent = ent?;
        if !ent.file_type()?.is_dir() {
            continue;
        }
        let name = ent.file_name();
        let name = name.to_string_lossy();
        if name.len() != 4 || !name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let path = ent.path().join(format!("{code}.json"));
        match read_kline_file(&path) {
            Ok(bars) => all.extend(bars),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    if all.is_empty() {
        return Err(anyhow!("无本地 K 线: {code}"));
    }
    all.sort_by(|a, b| a.date.cmp(&b.date));
    Ok(all)
}

fn read_kline_file(path: &Path) -> std::io::Result<Vec<KlineBar>> {
    let text = fs::read_to_string(path)?;
    let data: KlineFile =
        serde_json::from_str(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    Ok(data
        .items
        .into_iter()
        .filter(|it| !it.date.trim().is_empty())
        .map(|it| KlineBar {
            date: it.date.trim().to_string(),
            open: it.open,
            high: it.high,
            low: it.low,
            close: it.close,
            dps: it.dps.max(0.0),
        })
        .collect())
}

pub const KDJ_PERIOD: usize = 9;

pub fn merge_today_bar(bars: &[KlineBar], price: Option<f64>, today: &str) -> Vec<KlineBar> {
    let Some(p) = price.filter(|v| *v > 0.0) else {
        return bars.to_vec();
    };
    if bars.is_empty() {
        return bars.to_vec();
    }
    let mut out = bars.to_vec();
    let last = out.last_mut().unwrap();
    if last.date == today {
        last.close = p;
        if p > last.high {
            last.high = p;
        }
        if p < last.low || last.low <= 0.0 {
            last.low = p;
        }
        return out;
    }
    if last.date.as_str() > today {
        return out;
    }
    let open = if last.close > 0.0 { last.close } else { p };
    let mut hi = open;
    let mut lo = open;
    if p > hi {
        hi = p;
    }
    if p < lo {
        lo = p;
    }
    out.push(KlineBar {
        date: today.to_string(),
        open,
        high: hi,
        low: lo,
        close: p,
        dps: 0.0,
    });
    out
}

pub fn calc_kdj_k(bars: &[KlineBar]) -> Option<f64> {
    if bars.len() < KDJ_PERIOD {
        return None;
    }
    let mut k = 50.0;
    let mut d = 50.0;
    for i in 0..bars.len() {
        if i + 1 < KDJ_PERIOD {
            continue;
        }
        let start = i + 1 - KDJ_PERIOD;
        let mut hi = bars[start].high;
        let mut lo = bars[start].low;
        for bar in &bars[start + 1..=i] {
            if bar.high > hi {
                hi = bar.high;
            }
            if bar.low < lo {
                lo = bar.low;
            }
        }
        let close = bars[i].close;
        let rsv = if hi > lo {
            (close - lo) / (hi - lo) * 100.0
        } else {
            50.0
        };
        k = k * 2.0 / 3.0 + rsv / 3.0;
        d = d * 2.0 / 3.0 + k / 3.0;
        let _ = d;
    }
    Some(k)
}

#[derive(Debug, Clone, Deserialize)]
pub struct HoldFile {
    #[serde(default)]
    pub total: f64,
    #[serde(default)]
    pub float_profit: f64,
    #[serde(default)]
    pub total_value: f64,
    #[serde(default)]
    pub items: Vec<HoldItem>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HoldItem {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub amount: f64,
    #[serde(default)]
    pub cost: f64,
    #[serde(default)]
    pub cost_value: Option<f64>,
    #[serde(default)]
    pub price: f64,
    #[serde(default)]
    pub market_value: f64,
}

impl HoldItem {
    pub fn resolved_cost_value(&self) -> f64 {
        match self.cost_value {
            Some(v) => v,
            None => self.amount * self.cost,
        }
    }

    pub fn resolved_market_value(&self) -> f64 {
        if self.market_value > 0.0 {
            self.market_value
        } else {
            self.amount * self.price
        }
    }
}

pub fn load_hold(cfg: &AppConfig) -> Result<HoldFile> {
    let path = cfg.etf_hold_json();
    let text = fs::read_to_string(&path).with_context(|| format!("读取 {}", path.display()))?;
    let data: HoldFile = serde_json::from_str(&text)?;
    Ok(data)
}
