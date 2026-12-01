//! 读取 etf_hold.json 与 etf_hold/yyyy-mm-dd.json。

use std::fs;

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::config::AppConfig;

#[derive(Clone, Debug)]
pub struct Position {
    pub code: String,
    pub name: String,
    pub amount: f64,
    pub price: f64,
    #[allow(dead_code)]
    pub cost: f64,
    pub cost_value: f64,
    pub market_value: f64,
    pub pnl: f64,
    pub pnl_pct: f64,
    pub weight: f64,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub fetched_at: String,
    pub date: String,
    pub total: f64,
    pub float_profit: f64,
    pub total_value: f64,
    pub available: f64,
    pub items: Vec<Position>,
    pub cost_sum: f64,
}

#[derive(Clone, Debug)]
pub struct HistoryItem {
    pub code: String,
    pub name: String,
    pub market_value: f64,
    pub cost_value: f64,
}

#[derive(Clone, Debug)]
pub struct HistoryPoint {
    pub date: String,
    pub total: f64,
    pub total_value: f64,
    pub float_profit: f64,
    pub pnl_pct: f64,
    pub items: Vec<HistoryItem>,
}

#[derive(Deserialize)]
struct RawFile {
    fetched_at: Option<String>,
    date: Option<String>,
    total: Option<f64>,
    float_profit: Option<f64>,
    total_value: Option<f64>,
    available: Option<f64>,
    items: Option<Vec<RawItem>>,
}

#[derive(Deserialize)]
struct RawItem {
    code: Option<String>,
    name: Option<String>,
    amount: Option<f64>,
    cost: Option<f64>,
    cost_value: Option<f64>,
    price: Option<f64>,
    market_value: Option<f64>,
}

pub fn load_snapshot(cfg: &AppConfig) -> Result<Snapshot> {
    let path = cfg.etf_hold_json();
    let text = fs::read_to_string(&path).with_context(|| format!("读取 {}", path.display()))?;
    parse_snapshot(&text)
}

pub fn load_history(cfg: &AppConfig) -> Result<Vec<HistoryPoint>> {
    let dir = cfg.etf_hold_folder();
    let mut points = Vec::new();
    let rd = fs::read_dir(&dir).with_context(|| format!("读取 {}", dir.display()))?;
    for ent in rd.flatten() {
        let name = ent.file_name();
        let name = name.to_string_lossy();
        if name == "index.json" || !name.ends_with(".json") {
            continue;
        }
        let stem = name.trim_end_matches(".json");
        if stem.len() != 10 {
            continue;
        }
        let text = fs::read_to_string(ent.path())?;
        let snap = parse_snapshot(&text)?;
        let pnl_pct = if snap.cost_sum > 0.0 {
            snap.float_profit / snap.cost_sum * 100.0
        } else {
            0.0
        };
        points.push(HistoryPoint {
            date: if snap.date.is_empty() {
                stem.to_string()
            } else {
                snap.date
            },
            total: snap.total,
            total_value: snap.total_value,
            float_profit: snap.float_profit,
            pnl_pct,
            items: snap
                .items
                .iter()
                .map(|it| HistoryItem {
                    code: it.code.clone(),
                    name: it.name.clone(),
                    market_value: it.market_value,
                    cost_value: it.cost_value,
                })
                .collect(),
        });
    }
    points.sort_by(|a, b| a.date.cmp(&b.date));
    Ok(points)
}

fn parse_snapshot(text: &str) -> Result<Snapshot> {
    let raw: RawFile = serde_json::from_str(text)?;
    let mut items = Vec::new();
    for it in raw.items.unwrap_or_default() {
        let amount = it.amount.unwrap_or(0.0);
        let cost = it.cost.unwrap_or(0.0);
        let price = it.price.unwrap_or(0.0);
        let cost_value = it.cost_value.unwrap_or(amount * cost);
        let market_value = it.market_value.filter(|v| *v > 0.0).unwrap_or(amount * price);
        let pnl = market_value - cost_value;
        let pnl_pct = if cost > 0.0 {
            (price - cost) / cost * 100.0
        } else {
            0.0
        };
        items.push(Position {
            code: it.code.unwrap_or_default(),
            name: it.name.unwrap_or_default(),
            amount,
            price,
            cost,
            cost_value,
            market_value,
            pnl,
            pnl_pct,
            weight: 0.0,
        });
    }
    let mv_sum: f64 = items.iter().map(|r| r.market_value).sum();
    let cost_sum: f64 = items.iter().map(|r| r.cost_value).sum();
    for row in &mut items {
        row.weight = if mv_sum > 0.0 {
            row.market_value / mv_sum * 100.0
        } else {
            0.0
        };
    }
    Ok(Snapshot {
        fetched_at: raw.fetched_at.unwrap_or_default(),
        date: raw.date.unwrap_or_default(),
        total: raw.total.unwrap_or(0.0),
        float_profit: raw.float_profit.unwrap_or(0.0),
        total_value: raw.total_value.unwrap_or(mv_sum),
        available: raw.available.unwrap_or(0.0),
        items,
        cost_sum,
    })
}
