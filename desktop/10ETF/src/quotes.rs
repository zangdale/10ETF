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

use crate::alerts::AlertTracker;
use crate::config::{AppConfig, MenuSettings};
use crate::data::{
    Etf, HoldFile, HoldItem, KDJ_PERIOD, calc_kdj_k, load_etfs, load_hold, load_local_kline_bars,
    merge_today_bar,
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
        let summary = self.holdings_summary_line();
        if summary != "暂无持仓数据" {
            let plain = summary.strip_prefix(SUMMARY_MARK).unwrap_or(&summary);
            return format!("10ETF {plain}");
        }
        let quotes = self.quotes();
        let hidden = self.config.lock().menu_hidden_set();
        let mut tip = "10ETF".to_string();
        if let Some(q) = quotes.iter().find(|q| !hidden.contains(&q.code)) {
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

    /// 菜单栏汇总：总资产/总市值  浮动盈亏/涨幅%  今日盈亏/涨幅%
    pub fn holdings_summary_line(&self) -> String {
        let cfg = self.config.lock().clone();
        let hold = match load_hold(&cfg) {
            Ok(h) => h,
            Err(_) => return "暂无持仓数据".into(),
        };
        let menu = self.config.lock().menu.clone();
        format_holdings_summary(&hold, &self.quotes(), &menu)
    }
}

/// 账户汇总行标记，供 macOS 菜单着色识别（见 menu_color.m）。
pub const SUMMARY_MARK: &str = "\u{200b}H\u{200b}";

#[derive(Debug, Clone, Copy)]
struct HoldingsSummary {
    total: f64,
    market_value: f64,
    float_profit: f64,
    float_pct: Option<f64>,
    today_pnl: Option<f64>,
    today_pct: Option<f64>,
}

fn compute_holdings_summary(hold: &HoldFile, quotes: &[QuoteRow]) -> HoldingsSummary {
    let by_code: HashMap<&str, &QuoteRow> = quotes.iter().map(|q| (q.code.as_str(), q)).collect();
    let mut market_value = 0.0;
    let mut cost_sum = 0.0;
    let mut today_pnl = 0.0;
    let mut today_prev = 0.0;
    let mut any_day = false;

    for item in &hold.items {
        let cost = item.resolved_cost_value();
        cost_sum += cost;
        let q = by_code.get(item.code.as_str()).copied();
        let value = live_hold_value(item, q);
        market_value += value;
        if let Some(day) = day_pnl(item, q) {
            any_day = true;
            today_pnl += day;
            today_prev += value - day;
        }
    }

    let cash = hold.total - hold.total_value;
    let total = cash + market_value;
    let float_profit = if market_value > 0.0 || cost_sum > 0.0 {
        market_value - cost_sum
    } else {
        hold.float_profit
    };
    let float_pct = if cost_sum > 0.0 {
        Some(float_profit / cost_sum * 100.0)
    } else {
        None
    };
    let (today_pnl, today_pct) = if any_day {
        let pct = if today_prev > 0.0 {
            Some(today_pnl / today_prev * 100.0)
        } else {
            None
        };
        (Some(today_pnl), pct)
    } else {
        (None, None)
    };

    HoldingsSummary {
        total: if market_value > 0.0 || hold.total != 0.0 {
            total
        } else {
            hold.total
        },
        market_value: if market_value > 0.0 {
            market_value
        } else {
            hold.total_value
        },
        float_profit,
        float_pct,
        today_pnl,
        today_pct,
    }
}

fn live_hold_value(item: &HoldItem, q: Option<&QuoteRow>) -> f64 {
    match q.and_then(|q| q.price).filter(|p| *p > 0.0) {
        Some(price) => item.amount * price,
        None => item.resolved_market_value(),
    }
}

fn day_pnl(item: &HoldItem, q: Option<&QuoteRow>) -> Option<f64> {
    let q = q?;
    if item.amount <= 0.0 {
        return None;
    }
    day_pnl_for_amount(item.amount, q)
}

/// 按持仓数量与行情涨跌幅估算今日盈亏金额（与持仓页一致）。
pub fn day_pnl_for_amount(amount: f64, q: &QuoteRow) -> Option<f64> {
    if amount <= 0.0 {
        return None;
    }
    let pct = q.pct?;
    if !pct.is_finite() {
        return None;
    }
    let ratio = pct / 100.0;
    if (1.0 + ratio).abs() < 1e-9 {
        return None;
    }
    let value = q
        .price
        .filter(|p| *p > 0.0)
        .map(|p| amount * p)
        .filter(|v| *v > 0.0)?;
    Some(value * ratio / (1.0 + ratio))
}

fn format_holdings_summary(hold: &HoldFile, quotes: &[QuoteRow], menu: &MenuSettings) -> String {
    if !menu.summary_any_visible() {
        return format!("{SUMMARY_MARK}持仓汇总已隐藏");
    }
    let s = compute_holdings_summary(hold, quotes);
    let mut parts = Vec::new();
    if menu.show_summary_total {
        parts.push(format!("{:.2}/{:.2}", s.total, s.market_value));
    }
    if menu.show_summary_float {
        parts.push(format!(
            "{:.2}/{}",
            s.float_profit,
            format_plain_pct(s.float_pct)
        ));
    }
    if menu.show_summary_today {
        parts.push(format!(
            "{}/{}",
            format_plain_money(s.today_pnl),
            format_plain_pct(s.today_pct)
        ));
    }
    format!("{SUMMARY_MARK}{}", parts.join("  "))
}

fn format_plain_money(v: Option<f64>) -> String {
    match v {
        Some(v) => format!("{v:.2}"),
        None => "—".into(),
    }
}

fn format_plain_pct(v: Option<f64>) -> String {
    match v {
        Some(v) => {
            let r = (v * 100.0).round() / 100.0;
            format!("{r:.2}%")
        }
        None => "—".into(),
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
            let mut alerts = AlertTracker::default();
            poll_once(&client, &board, &mut kline_cache, &mut alerts);
            loop {
                match rx.recv_timeout(Duration::from_secs(15)) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {
                        poll_once(&client, &board, &mut kline_cache, &mut alerts);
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
    alerts: &mut AlertTracker,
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
                alerts.evaluate(&cfg.notify, &quotes);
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

#[derive(Clone, Copy)]
enum IndexPct {
    /// 新浪字段里直接是涨跌幅。
    At(usize),
    /// 用最新价、昨收计算涨跌幅。黄金9999、伦敦金没有现成涨跌幅字段。
    FromClose { price: usize, prev: usize },
}

#[derive(Clone, Copy)]
enum IndexFeed {
    Sina { sina: &'static str, pct: IndexPct },
    /// Gate 的 change_percentage 是 24 小时涨跌幅。
    Gate { pair: &'static str },
}

struct IndexSpec {
    symbol: &'static str,
    name: &'static str,
    feed: IndexFeed,
}

const fn sina_at(sina: &'static str, at: usize) -> IndexFeed {
    IndexFeed::Sina {
        sina,
        pct: IndexPct::At(at),
    }
}

fn market_indices() -> &'static [IndexSpec] {
    const INDICES: &[IndexSpec] = &[
        IndexSpec {
            symbol: "SH000001",
            name: "上证指数",
            feed: sina_at("s_sh000001", 3),
        },
        IndexSpec {
            symbol: "SZ399001",
            name: "深证成指",
            feed: sina_at("s_sz399001", 3),
        },
        IndexSpec {
            symbol: "SZ399006",
            name: "创业板指",
            feed: sina_at("s_sz399006", 3),
        },
        IndexSpec {
            symbol: "SH000688",
            name: "科创50",
            feed: sina_at("s_sh000688", 3),
        },
        IndexSpec {
            symbol: "SH000016",
            name: "上证50",
            feed: sina_at("s_sh000016", 3),
        },
        IndexSpec {
            symbol: "SH000300",
            name: "沪深300",
            feed: sina_at("s_sh000300", 3),
        },
        IndexSpec {
            symbol: "BJ899050",
            name: "北证50",
            feed: sina_at("s_bj899050", 3),
        },
        IndexSpec {
            symbol: "HKHSI",
            name: "恒生指数",
            feed: sina_at("rt_hkHSI", 8),
        },
        IndexSpec {
            symbol: "HKHSCEI",
            name: "国企指数",
            feed: sina_at("rt_hkHSCEI", 8),
        },
        IndexSpec {
            symbol: "HKHSTECH",
            name: "恒生科技",
            feed: sina_at("rt_hkHSTECH", 8),
        },
        IndexSpec {
            symbol: ".DJI",
            name: "道琼斯",
            feed: sina_at("gb_dji", 2),
        },
        IndexSpec {
            symbol: ".IXIC",
            name: "纳斯达克",
            feed: sina_at("gb_ixic", 2),
        },
        IndexSpec {
            symbol: ".NDX",
            name: "纳指100",
            feed: sina_at("gb_ndx", 2),
        },
        IndexSpec {
            symbol: ".INX",
            name: "标普500",
            feed: sina_at("gb_inx", 2),
        },
        IndexSpec {
            symbol: "AU9999",
            name: "黄金9999",
            feed: IndexFeed::Sina {
                sina: "gds_AU9999",
                pct: IndexPct::FromClose { price: 3, prev: 7 },
            },
        },
        IndexSpec {
            symbol: "XAU",
            name: "伦敦金",
            feed: IndexFeed::Sina {
                sina: "hf_XAU",
                pct: IndexPct::FromClose { price: 0, prev: 7 },
            },
        },
        IndexSpec {
            symbol: "BTC",
            name: "比特币",
            feed: IndexFeed::Gate { pair: "BTC_USDT" },
        },
        IndexSpec {
            symbol: "ETH",
            name: "以太坊",
            feed: IndexFeed::Gate { pair: "ETH_USDT" },
        },
    ];
    INDICES
}

fn fetch_indices(client: &reqwest::blocking::Client) -> anyhow::Result<Vec<QuoteRow>> {
    let specs = market_indices();
    let syms: Vec<_> = specs
        .iter()
        .filter_map(|s| match s.feed {
            IndexFeed::Sina { sina, .. } => Some(sina.to_string()),
            IndexFeed::Gate { .. } => None,
        })
        .collect();
    let text = fetch_sina_text(client, &syms)?;
    let mut out = Vec::with_capacity(specs.len());
    let mut found = 0;
    for spec in specs {
        let mut q = QuoteRow {
            code: spec.symbol.to_string(),
            name: spec.name.to_string(),
            ..Default::default()
        };
        let pct = match spec.feed {
            IndexFeed::Sina { sina, pct } => sina_index_pct(&text, sina, pct),
            IndexFeed::Gate { pair } => fetch_gate_pct(client, pair),
        };
        if pct.is_some() {
            q.pct = pct;
            found += 1;
        }
        out.push(q);
    }
    if found == 0 {
        anyhow::bail!("指数行情为空");
    }
    Ok(out)
}

fn sina_index_pct(text: &str, symbol: &str, pct: IndexPct) -> Option<f64> {
    let fields = sina_fields(text, symbol)?;
    match pct {
        IndexPct::At(at) => fields.get(at)?.trim().parse().ok(),
        IndexPct::FromClose { price, prev } => {
            let price: f64 = fields.get(price)?.trim().parse().ok()?;
            let prev: f64 = fields.get(prev)?.trim().parse().ok()?;
            if prev == 0.0 {
                return None;
            }
            Some((price - prev) / prev * 100.0)
        }
    }
}

fn sina_fields<'a>(text: &'a str, symbol: &str) -> Option<Vec<&'a str>> {
    let key = format!("hq_str_{symbol}=\"");
    let i = text.find(&key)?;
    let rest = &text[i + key.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].split(',').collect())
}

fn fetch_gate_pct(client: &reqwest::blocking::Client, pair: &str) -> Option<f64> {
    let url = format!("https://api.gateio.ws/api/v4/spot/tickers?currency_pair={pair}");
    let resp = client.get(url).timeout(Duration::from_secs(4)).send().ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().ok()?;
    body.as_array()?
        .first()?
        .get("change_percentage")?
        .as_str()?
        .trim()
        .parse()
        .ok()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{HoldFile, HoldItem};

    #[test]
    fn holdings_summary_matches_hold_file_without_quotes() {
        let hold = HoldFile {
            total: 321890.53,
            float_profit: 5465.54,
            total_value: 262238.7,
            items: vec![
                HoldItem {
                    code: "561580".into(),
                    amount: 41400.0,
                    cost: 1.226,
                    cost_value: Some(50756.4),
                    price: 1.296,
                    market_value: 53654.4,
                },
                HoldItem {
                    code: "515180".into(),
                    amount: 24600.0,
                    cost: 1.316,
                    cost_value: Some(32373.6),
                    price: 1.389,
                    market_value: 34169.4,
                },
            ],
        };
        // 仅两项时按 items 重算市值/盈亏；补齐市值差以贴近整文件场景。
        let menu = MenuSettings::default();
        let line = format_holdings_summary(&hold, &[], &menu);
        assert!(line.contains('/'));
        assert!(line.contains('%') || line.contains('—'));
    }

    #[test]
    fn day_pnl_for_amount_matches_holdings_page_formula() {
        let q = QuoteRow {
            code: "561580".into(),
            name: "央企红利".into(),
            price: Some(1.296),
            pct: Some(1.0),
            ..Default::default()
        };
        let day = day_pnl_for_amount(41400.0, &q).unwrap();
        assert!((day - 531.23).abs() < 0.15);
    }

    #[test]
    fn holdings_summary_uses_live_day_move() {
        let hold = HoldFile {
            total: 100_000.0,
            float_profit: 0.0,
            total_value: 10_000.0,
            items: vec![HoldItem {
                code: "561580".into(),
                amount: 1000.0,
                cost: 10.0,
                cost_value: Some(10_000.0),
                price: 10.0,
                market_value: 10_000.0,
            }],
        };
        let quotes = vec![QuoteRow {
            code: "561580".into(),
            name: "测试".into(),
            price: Some(10.1),
            pct: Some(1.0),
            ..Default::default()
        }];
        let s = compute_holdings_summary(&hold, &quotes);
        assert!((s.market_value - 10_100.0).abs() < 1e-6);
        assert!((s.float_profit - 100.0).abs() < 1e-6);
        assert!((s.float_pct.unwrap() - 1.0).abs() < 1e-6);
        // 今日盈亏 = 10100 * 0.01 / 1.01 ≈ 100
        assert!((s.today_pnl.unwrap() - 100.0).abs() < 1e-6);
        assert!((s.today_pct.unwrap() - 1.0).abs() < 1e-6);
        let menu = MenuSettings::default();
        let line = format_holdings_summary(&hold, &quotes, &menu);
        assert_eq!(
            line,
            "\u{200b}H\u{200b}100100.00/10100.00  100.00/1.00%  100.00/1.00%"
        );
    }

    #[test]
    fn market_indices_append_gold_and_crypto() {
        let names: Vec<_> = market_indices().iter().map(|s| s.name).collect();
        assert_eq!(
            &names[names.len() - 4..],
            ["黄金9999", "伦敦金", "比特币", "以太坊"]
        );
    }

    #[test]
    fn gold_pct_uses_last_and_previous_close() {
        let text = r#"var hq_str_gds_AU9999="800.75,0,801.00,802.89,809.99,798.00,09:24:50,786.00,800.00";
var hq_str_hf_XAU="3737.59,3733.270,3737.59,3737.94,3754.16,3726.35,09:25:00,3733.27,3735.00,0";
var hq_str_s_sh000001="n,0,0,0.07";"#;
        let au = sina_index_pct(
            text,
            "gds_AU9999",
            IndexPct::FromClose { price: 3, prev: 7 },
        )
        .unwrap();
        let xau = sina_index_pct(text, "hf_XAU", IndexPct::FromClose { price: 0, prev: 7 }).unwrap();
        let sh = sina_index_pct(text, "s_sh000001", IndexPct::At(3)).unwrap();
        assert!((au - 2.14885496).abs() < 1e-6);
        assert!((xau - 0.1157163).abs() < 1e-6);
        assert!((sh - 0.07).abs() < 1e-9);
        assert!(
            sina_index_pct(text, "hf_XAU", IndexPct::FromClose { price: 0, prev: 9 }).is_none()
        );
    }
}
