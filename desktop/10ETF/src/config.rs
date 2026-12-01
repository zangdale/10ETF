use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    /// 项目根目录：存放 index.html / history.html / kline.html / backtest.html 等页面
    pub root_dir: PathBuf,
    /// etf_hold.json 与 etf_hold/ 所在目录（通常等于 root_dir）
    pub etf_hold_dir: PathBuf,
    /// kline/ 目录（内含 info.json 与按年的 code.json）
    pub kline_dir: PathBuf,
    /// 本地静态服务端口
    pub port: u16,
}

impl Default for AppConfig {
    fn default() -> Self {
        let root = default_root_dir();
        Self {
            etf_hold_dir: root.clone(),
            kline_dir: root.join("kline"),
            root_dir: root,
            port: 18765,
        }
    }
}

impl AppConfig {
    pub fn load() -> Self {
        let path = config_path();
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
        let path = config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        fs::write(path, text)?;
        Ok(())
    }

    pub fn normalize(&mut self) {
        if self.port == 0 {
            self.port = 18765;
        }
        if self.root_dir.as_os_str().is_empty() {
            self.root_dir = default_root_dir();
        }
        if self.etf_hold_dir.as_os_str().is_empty() {
            self.etf_hold_dir = self.root_dir.clone();
        }
        if self.kline_dir.as_os_str().is_empty() {
            self.kline_dir = self.root_dir.join("kline");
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

fn config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("10ETF")
        .join("config.json")
}

fn default_root_dir() -> PathBuf {
    // desktop/10ETF -> desktop -> 10ETF 仓库根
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
        if let Ok(resolved) = c.canonicalize() {
            if looks_like_root(&resolved) {
                return resolved;
            }
        } else if looks_like_root(&c) {
            return c;
        }
    }
    PathBuf::from(".")
}

fn looks_like_root(path: &Path) -> bool {
    path.join("index.html").is_file()
        && path.join("etf_hold.json").is_file()
        && path.join("kline").join("info.json").is_file()
}
