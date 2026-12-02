use std::fs;
use std::path::PathBuf;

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
