//! 行情 / 溢价 / KDJ / 大盘指数（对齐 Go tray）。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use chrono::Local;
use gpui::Global;
use parking_lot::Mutex;
use serde_json::Value;

use crate::config::AppConfig;
use crate::data::{
    Etf, KDJ_PERIOD, calc_kdj_k, load_etfs, load_local_kline_bars, merge_today_bar,
};

#[derive(Debug, Clone, Default)]
pub struct QuoteRow {
    pub code: String,
    pub name: String,
    pub price: Option<f64>,
    pub pct: Option<f64>,
    pub premium: Option<f64>,
    pub kdj_k: Option<f64>,
}

#[derive(Clone)]
pub struct RefreshHandle {
    tx: Sender<()>,
}

impl RefreshHandle {
    pub fn request(&self) {
        let _ = self.tx.send(());
    }
}

pub struct AppState {
    pub config: Arc<Mutex<AppConfig>>,
    pub refresh: RefreshHandle,
    quotes: Arc<Mutex<Vec<QuoteRow>>>,
    indices: Arc<Mutex<Vec<QuoteRow>>>,
    status: Arc<Mutex<String>>,
}

impl Global for AppState {}

#[derive(Clone)]
pub struct QuoteFeed {
    quotes: Arc<Mutex<Vec<QuoteRow>>>,
    status: Arc<Mutex<String>>,
}

impl QuoteFeed {
    pub fn snapshot(&self) -> (String, Vec<QuoteRow>) {
        (self.status.lock().clone(), self.quotes.lock().clone())
    }
}

impl AppState {
    pub fn feed(&self) -> QuoteFeed {
        QuoteFeed {
            quotes: Arc::clone(&self.quotes),
            status: Arc::clone(&self.status),
        }
    }

    pub fn quotes(&self) -> Vec<QuoteRow> {
        self.quotes.lock().clone()
    }

    pub fn indices(&self) -> Vec<QuoteRow> {
        self.indices.lock().clone()
    }

    pub fn status_line(&self) -> String {
        self.status.lock().clone()
    }

    pub fn tooltip(&self) -> String {
        let quotes = self.quotes();
        let mut tip = "10ETF 今日涨幅".to_string();
        if let Some(q) = quotes.first() {
            tip = format!(
                "{tip} · {} {} {} {}",
                q.name,
                format_price(q.price),
                format_pct_or_dash(q.pct),
                format_pct_or_dash(q.premium)
            );
        }
        tip
    }
}

struct SharedBoard {
    quotes: Arc<Mutex<Vec<QuoteRow>>>,
    indices: Arc<Mutex<Vec<QuoteRow>>>,
    status: Arc<Mutex<String>>,
    config: Arc<Mutex<AppConfig>>,
}

pub fn start_polling(config: AppConfig) -> AppState {
    let (tx, rx) = mpsc::channel::<()>();
    let refresh = RefreshHandle { tx };
    let quotes = Arc::new(Mutex::new(Vec::new()));
    let indices = Arc::new(Mutex::new(Vec::new()));
    let status = Arc::new(Mutex::new("正在获取行情…".into()));
    let config = Arc::new(Mutex::new(config));

    let board = SharedBoard {
        quotes: Arc::clone(&quotes),
        indices: Arc::clone(&indices),
        status: Arc::clone(&status),
        config: Arc::clone(&config),
    };

    thread::Builder::new()
        .name("10etf-quotes".into())
        .spawn(move || {
            let client = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(8))
                .user_agent("Mozilla/5.0")
                .build()
                .expect("http client");
            let mut kline_cache: HashMap<String, Vec<crate::data::KlineBar>> = HashMap::new();
            poll_once(&client, &board, &mut kline_cache);
            loop {
                match rx.recv_timeout(Duration::from_secs(15)) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {
                        poll_once(&client, &board, &mut kline_cache);
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .expect("spawn quote thread");

    AppState {
        config,
        refresh,
        quotes,
        indices,
        status,
    }
}

fn poll_once(
    client: &reqwest::blocking::Client,
    board: &SharedBoard,
    kline_cache: &mut HashMap<String, Vec<crate::data::KlineBar>>,
) {
    let cfg = board.config.lock().clone();
    match load_etfs(&cfg) {
        Ok(etfs) => match fetch_quotes(client, &etfs) {
            Ok(mut quotes) => {
                let prev = board.quotes.lock().clone();
                keep_premiums(&prev, &mut quotes);
                attach_premiums(client, &mut quotes);
                keep_premiums(&prev, &mut quotes);
                attach_kdj(&cfg, client, &mut quotes, kline_cache);
                keep_kdj(&prev, &mut quotes);
                *board.quotes.lock() = quotes;
                *board.status.lock() = format!("{} 更新", Local::now().format("%H:%M:%S"));
            }
            Err(err) => {
                let shown = !board.quotes.lock().is_empty();
                *board.status.lock() = if shown {
                    "行情获取失败，显示上次结果".into()
                } else {
                    "行情获取失败".into()
                };
                eprintln!("行情获取失败: {err:#}");
            }
        },
        Err(err) => {
            *board.status.lock() = err.to_string();
            eprintln!("{err:#}");
        }
    }

    match fetch_indices(client) {
        Ok(rows) => *board.indices.lock() = rows,
        Err(err) => eprintln!("指数行情获取失败: {err:#}"),
    }
}

fn secid(code: &str) -> String {
    let market = if code.starts_with('1') { "0" } else { "1" };
    format!("{market}.{code}")
}

fn sina_symbol(code: &str) -> String {
    if code.starts_with('1') {
        format!("sz{code}")
    } else {
        format!("sh{code}")
    }
}

pub fn xueqiu_url(code: &str) -> String {
    let exch = if code.starts_with('1') { "SZ" } else { "SH" };
    format!("https://xueqiu.com/S/{exch}{code}")
}

pub fn xueqiu_symbol_url(symbol: &str) -> String {
    format!("https://xueqiu.com/S/{symbol}")
}

fn fetch_quotes(
    client: &reqwest::blocking::Client,
    etfs: &[Etf],
) -> anyhow::Result<Vec<QuoteRow>> {
    let hosts = [
        "https://push2.eastmoney.com/api/qt/ulist.np/get",
        "https://push2delay.eastmoney.com/api/qt/ulist.np/get",
    ];
    let mut last = None;
    for host in hosts {
        match fetch_quotes_from(client, host, etfs) {
            Ok(v) => return Ok(v),
            Err(e) => last = Some(e),
        }
    }
    match fetch_sina(client, etfs) {
        Ok(v) => Ok(v),
        Err(e) => Err(last.unwrap_or(e)),
    }
}

fn fetch_quotes_from(
    client: &reqwest::blocking::Client,
    host: &str,
    etfs: &[Etf],
) -> anyhow::Result<Vec<QuoteRow>> {
    let ids: Vec<_> = etfs.iter().map(|e| secid(&e.code)).collect();
    let url = format!(
        "{host}?fltt=2&fields=f2,f3,f12,f14&secids={}&ut=fa5fd1943c7b386f172d6893dbfba10b",
        ids.join(",")
    );
    let resp = client
        .get(&url)
        .header("Referer", "https://quote.eastmoney.com/")
        .send()?;
    if !resp.status().is_success() {
        anyhow::bail!("行情接口 HTTP {}", resp.status());
    }
    let body: Value = resp.json()?;
    parse_eastmoney(etfs, &body)
}

fn parse_eastmoney(etfs: &[Etf], body: &Value) -> anyhow::Result<Vec<QuoteRow>> {
    let rc = body.get("rc").and_then(|v| v.as_i64()).unwrap_or(-1);
    let diff = body
        .pointer("/data/diff")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow::anyhow!("行情接口 rc={rc}"))?;
    if rc != 0 {
        anyhow::bail!("行情接口 rc={rc}");
    }
    let mut by_code: HashMap<String, (Option<f64>, Option<f64>)> = HashMap::new();
    for row in diff {
        let code = row
            .get("f12")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if code.is_empty() {
            continue;
        }
        by_code.insert(code, (num_field(row.get("f2")), num_field(row.get("f3"))));
    }
    let mut out = Vec::with_capacity(etfs.len());
    for e in etfs {
        let mut q = QuoteRow {
            code: e.code.clone(),
            name: e.name.clone(),
            ..Default::default()
        };
        if let Some((price, pct)) = by_code.get(&e.code) {
            q.price = *price;
            q.pct = *pct;
        }
        out.push(q);
    }
    sort_quotes(&mut out);
    Ok(out)
}

fn num_field(v: Option<&Value>) -> Option<f64> {
    let v = v?;
    match v {
        Value::Null => None,
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let s = s.trim().trim_end_matches('%');
            if s.is_empty() || s == "-" {
                None
            } else {
                s.parse().ok()
            }
        }
        _ => None,
    }
}

fn fetch_sina(
    client: &reqwest::blocking::Client,
    etfs: &[Etf],
) -> anyhow::Result<Vec<QuoteRow>> {
    let syms: Vec<_> = etfs.iter().map(|e| sina_symbol(&e.code)).collect();
    let text = fetch_sina_text(client, &syms)?;
    let mut out = Vec::with_capacity(etfs.len());
    let mut found = 0;
    for e in etfs {
        let mut q = QuoteRow {
            code: e.code.clone(),
            name: e.name.clone(),
            ..Default::default()
        };
        let key = format!("hq_str_{}=\"", sina_symbol(&e.code));
        if let Some(i) = text.find(&key) {
            let rest = &text[i + key.len()..];
            if let Some(end) = rest.find('"') {
                let fields: Vec<_> = rest[..end].split(',').collect();
                if fields.len() >= 4 {
                    if let (Ok(prev), Ok(price)) =
                        (fields[2].parse::<f64>(), fields[3].parse::<f64>())
                    {
                        if prev > 0.0 && price > 0.0 {
                            q.price = Some(price);
                            q.pct = Some((price - prev) / prev * 100.0);
                            found += 1;
                        }
                    }
                }
            }
        }
        out.push(q);
    }
    if found == 0 {
        anyhow::bail!("新浪行情为空");
    }
    sort_quotes(&mut out);
    Ok(out)
}

fn fetch_sina_text(
    client: &reqwest::blocking::Client,
    symbols: &[String],
) -> anyhow::Result<String> {
    let url = format!("https://hq.sinajs.cn/list={}", symbols.join(","));
    let resp = client
        .get(url)
        .header("Referer", "https://finance.sina.com.cn")
        .send()?;
    if !resp.status().is_success() {
        anyhow::bail!("新浪行情 HTTP {}", resp.status());
    }
    Ok(resp.text()?)
}

fn sort_quotes(quotes: &mut [QuoteRow]) {
    quotes.sort_by(|a, b| match (a.pct, b.pct) {
        (None, None) => a.code.cmp(&b.code),
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(x), Some(y)) => y
            .partial_cmp(&x)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.code.cmp(&b.code)),
    });
}

fn attach_premiums(client: &reqwest::blocking::Client, quotes: &mut [QuoteRow]) {
    for q in quotes.iter_mut() {
        if let Ok((price, iopv)) = fetch_iopv(client, &q.code) {
            let price = price.filter(|v| *v > 0.0).or(q.price);
            if let (Some(p), Some(i)) = (price, iopv.filter(|v| *v > 0.0)) {
                q.premium = Some((p / i - 1.0) * 100.0);
                if q.price.is_none() {
                    q.price = Some(p);
                }
            }
        }
    }
}

fn fetch_iopv(
    client: &reqwest::blocking::Client,
    code: &str,
) -> anyhow::Result<(Option<f64>, Option<f64>)> {
    let hosts = [
        "https://push2.eastmoney.com/api/qt/stock/get",
        "https://82.push2.eastmoney.com/api/qt/stock/get",
        "https://push2delay.eastmoney.com/api/qt/stock/get",
    ];
    let mut last = None;
    for host in hosts {
        match fetch_iopv_from(client, host, code) {
            Ok(v) => return Ok(v),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("净值失败")))
}

fn fetch_iopv_from(
    client: &reqwest::blocking::Client,
    host: &str,
    code: &str,
) -> anyhow::Result<(Option<f64>, Option<f64>)> {
    let url = format!(
        "{host}?invt=2&fltt=2&secid={}&fields=f43,f131&ut=fa5fd1943c7b386f172d6893dbfba10b",
        secid(code)
    );
    let resp = client
        .get(url)
        .header("Referer", "https://quote.eastmoney.com/")
        .timeout(Duration::from_secs(3))
        .send()?;
    if !resp.status().is_success() {
        anyhow::bail!("净值接口 HTTP {}", resp.status());
    }
    let body: Value = resp.json()?;
    let rc = body.get("rc").and_then(|v| v.as_i64()).unwrap_or(-1);
    let data = body
        .get("data")
        .ok_or_else(|| anyhow::anyhow!("净值 rc={rc}"))?;
    if rc != 0 {
        anyhow::bail!("净值 rc={rc}");
    }
    Ok((num_field(data.get("f43")), num_field(data.get("f131"))))
}

fn keep_premiums(prev: &[QuoteRow], next: &mut [QuoteRow]) {
    let saved: HashMap<_, _> = prev
        .iter()
        .filter_map(|q| q.premium.map(|v| (q.code.clone(), v)))
        .collect();
    for q in next.iter_mut() {
        if q.premium.is_none() {
            if let Some(v) = saved.get(&q.code) {
                q.premium = Some(*v);
            }
        }
    }
}

fn keep_kdj(prev: &[QuoteRow], next: &mut [QuoteRow]) {
    let saved: HashMap<_, _> = prev
        .iter()
        .filter_map(|q| q.kdj_k.map(|v| (q.code.clone(), v)))
        .collect();
    for q in next.iter_mut() {
        if q.kdj_k.is_none() {
            if let Some(v) = saved.get(&q.code) {
                q.kdj_k = Some(*v);
            }
        }
    }
}

fn attach_kdj(
    cfg: &AppConfig,
    client: &reqwest::blocking::Client,
    quotes: &mut [QuoteRow],
    cache: &mut HashMap<String, Vec<crate::data::KlineBar>>,
) {
    let today = Local::now().format("%Y-%m-%d").to_string();
    for q in quotes.iter_mut() {
        let bars = match bars_for_kdj(cfg, client, &q.code, cache) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let bars = merge_today_bar(&bars, q.price, &today);
        if let Some(k) = calc_kdj_k(&bars) {
            q.kdj_k = Some(k);
        }
    }
}

fn bars_for_kdj(
    cfg: &AppConfig,
    client: &reqwest::blocking::Client,
    code: &str,
    cache: &mut HashMap<String, Vec<crate::data::KlineBar>>,
) -> anyhow::Result<Vec<crate::data::KlineBar>> {
    let key = format!("{}|{code}", cfg.kline_dir.display());
    if let Some(cached) = cache.get(&key) {
        if cached.len() >= KDJ_PERIOD {
            return Ok(cached.clone());
        }
    }
    let mut bars = load_local_kline_bars(cfg, code).unwrap_or_default();
    if bars.len() < KDJ_PERIOD {
        let end = Local::now().format("%Y-%m-%d").to_string();
        let start = (Local::now() - chrono::Duration::days(180))
            .format("%Y-%m-%d")
            .to_string();
        if let Ok(fetched) = fetch_eastmoney_kline(client, code, &start, &end) {
            if !fetched.is_empty() {
                bars = fetched;
            }
        }
    }
    if bars.is_empty() {
        anyhow::bail!("无 K 线");
    }
    cache.insert(key, bars.clone());
    Ok(bars)
}

fn fetch_eastmoney_kline(
    client: &reqwest::blocking::Client,
    code: &str,
    start: &str,
    end: &str,
) -> anyhow::Result<Vec<crate::data::KlineBar>> {
    let beg = start.replace('-', "");
    let end = end.replace('-', "");
    let url = format!(
        "https://push2his.eastmoney.com/api/qt/stock/kline/get?secid={}&fields1=f1,f2,f3,f4,f5,f6&fields2=f51,f52,f53,f54,f55,f56,f57,f58,f59,f60,f61&klt=101&fqt=0&beg={beg}&end={end}&lmt=1000000",
        secid(code)
    );
    let resp = client
        .get(url)
        .header("Referer", "https://quote.eastmoney.com/")
        .send()?;
    if !resp.status().is_success() {
        anyhow::bail!("K 线 HTTP {}", resp.status());
    }
    let body: Value = resp.json()?;
    let klines = body
        .pointer("/data/klines")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow::anyhow!("K 线为空"))?;
    let mut out = Vec::new();
    for line in klines {
        let Some(s) = line.as_str() else { continue };
        let parts: Vec<_> = s.split(',').collect();
        if parts.len() < 6 || parts[0].len() != 10 {
            continue;
        }
        let (Ok(open), Ok(close), Ok(high), Ok(low)) = (
            parts[1].trim().parse(),
            parts[2].trim().parse(),
            parts[3].trim().parse(),
            parts[4].trim().parse(),
        ) else {
            continue;
        };
        out.push(crate::data::KlineBar {
            date: parts[0].trim().to_string(),
            open,
            high,
            low,
            close,
            dps: 0.0,
        });
    }
    if out.is_empty() {
        anyhow::bail!("K 线为空");
    }
    out.sort_by(|a, b| a.date.cmp(&b.date));
    Ok(out)
}

struct IndexSpec {
    symbol: &'static str,
    name: &'static str,
    sina: &'static str,
    pct_at: usize,
}

fn market_indices() -> &'static [IndexSpec] {
    &[
        IndexSpec {
            symbol: "SH000001",
            name: "上证指数",
            sina: "s_sh000001",
            pct_at: 3,
        },
        IndexSpec {
            symbol: "SZ399001",
            name: "深证成指",
            sina: "s_sz399001",
            pct_at: 3,
        },
        IndexSpec {
            symbol: "SZ399006",
            name: "创业板指",
            sina: "s_sz399006",
            pct_at: 3,
        },
        IndexSpec {
            symbol: "SH000688",
            name: "科创50",
            sina: "s_sh000688",
            pct_at: 3,
        },
        IndexSpec {
            symbol: "SH000016",
            name: "上证50",
            sina: "s_sh000016",
            pct_at: 3,
        },
        IndexSpec {
            symbol: "SH000300",
            name: "沪深300",
            sina: "s_sh000300",
            pct_at: 3,
        },
        IndexSpec {
            symbol: "BJ899050",
            name: "北证50",
            sina: "s_bj899050",
            pct_at: 3,
        },
        IndexSpec {
            symbol: "HKHSI",
            name: "恒生指数",
            sina: "rt_hkHSI",
            pct_at: 8,
        },
        IndexSpec {
            symbol: "HKHSCEI",
            name: "国企指数",
            sina: "rt_hkHSCEI",
            pct_at: 8,
        },
        IndexSpec {
            symbol: "HKHSTECH",
            name: "恒生科技",
            sina: "rt_hkHSTECH",
            pct_at: 8,
        },
        IndexSpec {
            symbol: ".DJI",
            name: "道琼斯",
            sina: "gb_dji",
            pct_at: 2,
        },
        IndexSpec {
            symbol: ".IXIC",
            name: "纳斯达克",
            sina: "gb_ixic",
            pct_at: 2,
        },
        IndexSpec {
            symbol: ".NDX",
            name: "纳指100",
            sina: "gb_ndx",
            pct_at: 2,
        },
        IndexSpec {
            symbol: ".INX",
            name: "标普500",
            sina: "gb_inx",
            pct_at: 2,
        },
    ]
}

fn fetch_indices(client: &reqwest::blocking::Client) -> anyhow::Result<Vec<QuoteRow>> {
    let specs = market_indices();
    let syms: Vec<_> = specs.iter().map(|s| s.sina.to_string()).collect();
    let text = fetch_sina_text(client, &syms)?;
    let mut out = Vec::with_capacity(specs.len());
    let mut found = 0;
    for spec in specs {
        let mut q = QuoteRow {
            code: spec.symbol.to_string(),
            name: spec.name.to_string(),
            ..Default::default()
        };
        if let Some(pct) = sina_pct(&text, spec.sina, spec.pct_at) {
            q.pct = Some(pct);
            found += 1;
        }
        out.push(q);
    }
    if found == 0 {
        anyhow::bail!("指数行情为空");
    }
    Ok(out)
}

fn sina_pct(text: &str, symbol: &str, at: usize) -> Option<f64> {
    let key = format!("hq_str_{symbol}=\"");
    let i = text.find(&key)?;
    let rest = &text[i + key.len()..];
    let end = rest.find('"')?;
    let fields: Vec<_> = rest[..end].split(',').collect();
    fields.get(at)?.trim().parse().ok()
}

fn format_price(v: Option<f64>) -> String {
    match v {
        Some(v) if v > 0.0 => format!("{v:.3}"),
        _ => "—".into(),
    }
}

fn format_pct_or_dash(v: Option<f64>) -> String {
    match v {
        Some(v) => {
            let r = (v * 100.0).round() / 100.0;
            if r == 0.0 {
                "0.00%".into()
            } else {
                format!("{r:+.2}%")
            }
        }
        None => "—".into(),
    }
}
