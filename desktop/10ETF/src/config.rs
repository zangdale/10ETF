use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use chrono::Timelike;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    /// etf_hold.json 与 etf_hold/ 所在目录
    pub etf_hold_dir: PathBuf,
    /// kline/ 目录（内含 info.json 与按年的 code.json）
    pub kline_dir: PathBuf,
    /// 旧配置里的端口，UDS 服务不使用
    #[serde(default = "default_port")]
    pub port: u16,
    /// 条件通知
    #[serde(default)]
    pub notify: NotifySettings,
    /// 菜单栏显示（账户汇总、ETF 列表等）
    #[serde(default)]
    pub menu: MenuSettings,
}

fn default_port() -> u16 {
    18765
}

impl Default for AppConfig {
    fn default() -> Self {
        let (hold, kline) = discover_data_dirs();
        Self {
            etf_hold_dir: hold,
            kline_dir: kline,
            port: default_port(),
            notify: NotifySettings::default(),
            menu: MenuSettings::default(),
        }
    }
}

impl AppConfig {
    pub fn load() -> Self {
        let path = config_file();
        match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<AppConfig>(&text) {
                Ok(mut cfg) => {
                    cfg.normalize();
                    cfg
                }
                Err(err) => {
                    eprintln!("配置解析失败，使用默认: {err}");
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = config_file();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        fs::write(path, text)?;
        Ok(())
    }

    pub fn normalize(&mut self) {
        if self.port == 0 {
            self.port = default_port();
        }
        let (hold, kline) = discover_data_dirs();
        if self.etf_hold_dir.as_os_str().is_empty() {
            self.etf_hold_dir = hold;
        }
        if self.kline_dir.as_os_str().is_empty() {
            self.kline_dir = kline;
        }
        self.notify.normalize();
        self.menu.normalize();
    }

    pub fn menu_hidden_set(&self) -> HashSet<String> {
        self.menu.hidden.iter().cloned().collect()
    }

    pub fn etf_hold_json(&self) -> PathBuf {
        self.etf_hold_dir.join("etf_hold.json")
    }

    pub fn etf_hold_folder(&self) -> PathBuf {
        self.etf_hold_dir.join("etf_hold")
    }

    pub fn kline_info(&self) -> PathBuf {
        self.kline_dir.join("info.json")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MenuSettings {
    /// 菜单栏账户汇总：总资产/总市值
    #[serde(default = "default_true")]
    pub show_summary_total: bool,
    /// 菜单栏账户汇总：浮动盈亏/涨幅
    #[serde(default = "default_true")]
    pub show_summary_float: bool,
    /// 菜单栏账户汇总：今日盈亏/涨幅
    #[serde(default = "default_true")]
    pub show_summary_today: bool,
    /// 不在菜单栏 ETF 列表中显示的代码
    #[serde(default)]
    pub hidden: Vec<String>,
}

impl MenuSettings {
    fn normalize(&mut self) {
        let mut seen = HashSet::new();
        self.hidden = self
            .hidden
            .iter()
            .map(|code| code.trim().to_string())
            .filter(|code| !code.is_empty() && seen.insert(code.clone()))
            .collect();
    }

    pub fn summary_any_visible(&self) -> bool {
        self.show_summary_total || self.show_summary_float || self.show_summary_today
    }

    #[cfg(test)]
    pub fn is_visible(&self, code: &str) -> bool {
        !self.hidden.iter().any(|c| c == code)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotifySettings {
    /// 总开关：关闭后不发送任何条件通知
    #[serde(default)]
    pub enabled: bool,
    /// 允许通知的开始时间（本地时区，HH:MM）。与 active_end 任一为空则不限制时段。
    #[serde(default)]
    pub active_start: String,
    /// 允许通知的结束时间（本地时区，HH:MM）。时段外不发送通知。
    #[serde(default)]
    pub active_end: String,
    #[serde(default)]
    pub rules: Vec<NotifyRule>,
}

impl Default for NotifySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            active_start: String::new(),
            active_end: String::new(),
            rules: Vec::new(),
        }
    }
}

impl NotifySettings {
    fn normalize(&mut self) {
        self.active_start = normalize_hm(&self.active_start).unwrap_or_default();
        self.active_end = normalize_hm(&self.active_end).unwrap_or_default();
        for rule in &mut self.rules {
            rule.normalize();
        }
        self.rules.retain(|r| !r.code.trim().is_empty());
    }

    /// 当前本地时间是否在允许通知的时间段内。
    pub fn in_active_window(&self) -> bool {
        self.in_active_window_at(chrono::Local::now().time())
    }

    /// 指定时刻是否在允许通知的时间段内。起止任一为空视为全天；起止相同视为全天。
    pub fn in_active_window_at(&self, now: chrono::NaiveTime) -> bool {
        let Some(start) = parse_hm(&self.active_start) else {
            return true;
        };
        let Some(end) = parse_hm(&self.active_end) else {
            return true;
        };
        if start == end {
            return true;
        }
        let now_mins = now.num_seconds_from_midnight() / 60;
        let start_mins = start.num_seconds_from_midnight() / 60;
        let end_mins = end.num_seconds_from_midnight() / 60;
        if start_mins < end_mins {
            now_mins >= start_mins && now_mins <= end_mins
        } else {
            // 跨午夜：例如 22:00–08:00
            now_mins >= start_mins || now_mins <= end_mins
        }
    }
}

fn parse_hm(s: &str) -> Option<chrono::NaiveTime> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    chrono::NaiveTime::parse_from_str(s, "%H:%M")
        .or_else(|_| chrono::NaiveTime::parse_from_str(s, "%H:%M:%S"))
        .ok()
}

fn normalize_hm(s: &str) -> Option<String> {
    let time = parse_hm(s)?;
    Some(time.format("%H:%M").to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotifyRule {
    #[serde(default = "new_rule_id")]
    pub id: String,
    pub code: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub metric: NotifyMetric,
    #[serde(default)]
    pub op: NotifyOp,
    #[serde(default)]
    pub value: f64,
    /// 条件持续满足时再次通知的间隔（秒）。0 表示仅在条件从假变真时通知一次。
    #[serde(default = "default_cooldown")]
    pub cooldown_secs: u64,
}

fn new_rule_id() -> String {
    format!(
        "r{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    )
}

fn default_true() -> bool {
    true
}

fn default_cooldown() -> u64 {
    300
}

impl NotifyRule {
    fn normalize(&mut self) {
        self.code = self.code.trim().to_string();
        if self.id.trim().is_empty() {
            self.id = new_rule_id();
        }
        if self.cooldown_secs > 86_400 {
            self.cooldown_secs = 86_400;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NotifyMetric {
    #[default]
    Price,
    K,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NotifyOp {
    #[default]
    Gt,
    Gte,
    Eq,
    Lte,
    Lt,
}

impl NotifyOp {
    pub fn label(self) -> &'static str {
        match self {
            Self::Gt => ">",
            Self::Gte => "≥",
            Self::Eq => "=",
            Self::Lte => "≤",
            Self::Lt => "<",
        }
    }

    pub fn matches(self, lhs: f64, rhs: f64) -> bool {
        match self {
            Self::Gt => lhs > rhs,
            Self::Gte => lhs >= rhs,
            Self::Eq => (lhs - rhs).abs() <= 1e-9 * (1.0 + rhs.abs()).max(1.0),
            Self::Lte => lhs <= rhs,
            Self::Lt => lhs < rhs,
        }
    }
}

impl NotifyMetric {
    pub fn label(self) -> &'static str {
        match self {
            Self::Price => "价格",
            Self::K => "K值",
        }
    }
}

pub fn config_file() -> PathBuf {
    if let Ok(path) = std::env::var("TEN_ETF_CONFIG") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("10ETF")
        .join("config.json")
}

fn discover_data_dirs() -> (PathBuf, PathBuf) {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.to_path_buf());
            candidates.push(dir.join(".."));
            candidates.push(dir.join("../.."));
            candidates.push(dir.join("../../.."));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.clone());
        candidates.push(cwd.join(".."));
        candidates.push(cwd.join("../.."));
    }
    for c in candidates {
        let resolved = c.canonicalize().unwrap_or(c);
        if resolved.join("etf_hold.json").is_file() && resolved.join("kline").join("info.json").is_file() {
            return (resolved.clone(), resolved.join("kline"));
        }
    }
    let fallback = PathBuf::from(".");
    (fallback.clone(), fallback.join("kline"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notify_op_compare() {
        assert!(NotifyOp::Gt.matches(2.0, 1.0));
        assert!(!NotifyOp::Gt.matches(1.0, 1.0));
        assert!(NotifyOp::Gte.matches(1.0, 1.0));
        assert!(NotifyOp::Eq.matches(1.0, 1.0));
        assert!(NotifyOp::Lte.matches(1.0, 1.0));
        assert!(NotifyOp::Lt.matches(0.9, 1.0));
    }

    #[test]
    fn old_config_without_notify_deserializes() {
        let text = r#"{"etf_hold_dir":"/tmp/hold","kline_dir":"/tmp/kline","port":18765}"#;
        let cfg: AppConfig = serde_json::from_str(text).unwrap();
        assert!(!cfg.notify.enabled);
        assert!(cfg.notify.rules.is_empty());
        assert!(cfg.notify.active_start.is_empty());
        assert!(cfg.notify.active_end.is_empty());
        assert!(cfg.notify.in_active_window());
        assert!(cfg.menu.hidden.is_empty());
        assert!(cfg.menu.show_summary_total);
        assert!(cfg.menu.show_summary_float);
        assert!(cfg.menu.show_summary_today);
        assert!(cfg.menu.is_visible("561580"));
    }

    #[test]
    fn notify_active_window() {
        let mut settings = NotifySettings::default();
        settings.active_start = "09:30".into();
        settings.active_end = "15:00".into();
        settings.normalize();

        let inside = chrono::NaiveTime::from_hms_opt(10, 0, 0).unwrap();
        let before = chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap();
        let after = chrono::NaiveTime::from_hms_opt(15, 1, 0).unwrap();
        let edge_start = chrono::NaiveTime::from_hms_opt(9, 30, 0).unwrap();
        let edge_end = chrono::NaiveTime::from_hms_opt(15, 0, 30).unwrap();
        assert!(settings.in_active_window_at(inside));
        assert!(!settings.in_active_window_at(before));
        assert!(!settings.in_active_window_at(after));
        assert!(settings.in_active_window_at(edge_start));
        assert!(settings.in_active_window_at(edge_end));

        settings.active_start = "22:00".into();
        settings.active_end = "08:00".into();
        settings.normalize();
        let night = chrono::NaiveTime::from_hms_opt(23, 0, 0).unwrap();
        let early = chrono::NaiveTime::from_hms_opt(7, 0, 0).unwrap();
        let midday = chrono::NaiveTime::from_hms_opt(12, 0, 0).unwrap();
        assert!(settings.in_active_window_at(night));
        assert!(settings.in_active_window_at(early));
        assert!(!settings.in_active_window_at(midday));
    }

    #[test]
    fn menu_hidden_normalizes() {
        let mut cfg = AppConfig::default();
        cfg.menu.hidden = vec![
            " 561580 ".into(),
            "".into(),
            "561580".into(),
            "159915".into(),
        ];
        cfg.menu.normalize();
        assert_eq!(cfg.menu.hidden, vec!["561580", "159915"]);
        assert!(!cfg.menu.is_visible("561580"));
        assert!(cfg.menu.is_visible("513100"));
    }
}
