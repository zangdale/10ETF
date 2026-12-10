//! 本地 UDS HTTP 服务。页面是桌面端自带 HTML，数据只读配置的 etf_hold / kline。

const CHART_JS: &[u8] = include_bytes!("html/chart.js");
const HOLDINGS_HTML: &str = include_str!("html/index.html");
const HISTORY_HTML: &str = include_str!("html/history.html");
const KLINE_HTML: &str = include_str!("html/kline.html");
const SIGNAL_HTML: &str = include_str!("html/signal.html");
const BACKTEST_HTML: &str = include_str!("html/backtest.html");
const SETTINGS_HTML: &str = include_str!("html/settings.html");

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use std::ffi::CStr;

use parking_lot::Mutex;

use crate::config::{self, AppConfig};
use crate::quotes::{QuoteFeed, RefreshHandle};

enum PickState {
    Idle,
    Pending,
    Done(Option<String>),
}

struct ServerState {
    config: Arc<Mutex<AppConfig>>,
    refresh: Option<RefreshHandle>,
    quotes: Option<QuoteFeed>,
    pick: Arc<Mutex<PickState>>,
}

pub struct UdsServer {
    pub socket: PathBuf,
}

static OPEN_WINDOW: AtomicBool = AtomicBool::new(false);

pub fn take_open_window() -> bool {
    OPEN_WINDOW.swap(false, Ordering::AcqRel)
}

/// 第二个进程连上已有服务，请它打开主窗口，然后自己退出。
pub fn ping_open_window() {
    let Ok(path) = default_socket_path() else {
        return;
    };
    let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&path) else {
        return;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
    let req = b"POST /api/raise HTTP/1.1\r\nHost: local\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    let _ = stream.write_all(req);
    let mut buf = [0u8; 128];
    let _ = stream.read(&mut buf);
}

impl gpui::Global for UdsServer {}

impl UdsServer {
    pub fn start(
        config: Arc<Mutex<AppConfig>>,
        refresh: RefreshHandle,
        quotes: QuoteFeed,
    ) -> anyhow::Result<Self> {
        let socket = default_socket_path()?;
        Self::start_at(socket, config, Some(refresh), Some(quotes))
    }

    pub fn start_at(
        socket: PathBuf,
        config: Arc<Mutex<AppConfig>>,
        refresh: Option<RefreshHandle>,
        quotes: Option<QuoteFeed>,
    ) -> anyhow::Result<Self> {
        if let Some(parent) = socket.parent() {
            fs::create_dir_all(parent)?;
        }
        if socket.exists() {
            fs::remove_file(&socket)?;
        }
        let listener = std::os::unix::net::UnixListener::bind(&socket)?;
        let path = socket.clone();
        let state = Arc::new(ServerState {
            config,
            refresh,
            quotes,
            pick: Arc::new(Mutex::new(PickState::Idle)),
        });
        thread::Builder::new()
            .name("10etf-uds".into())
            .spawn(move || accept_loop(listener, state))
            .map_err(|err| anyhow::anyhow!("启动 UDS 服务失败: {err}"))?;
        Ok(Self { socket: path })
    }
}

fn default_socket_path() -> anyhow::Result<PathBuf> {
    let dir = dirs::config_dir()
        .ok_or_else(|| anyhow::anyhow!("找不到配置目录"))?
        .join("10ETF");
    Ok(dir.join("http.sock"))
}

fn accept_loop(listener: std::os::unix::net::UnixListener, state: Arc<ServerState>) {
    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        let state = Arc::clone(&state);
        thread::spawn(move || {
            if let Err(err) = handle_client(stream, &state) {
                eprintln!("uds: {err}");
            }
        });
    }
}

fn handle_client(stream: std::os::unix::net::UnixStream, state: &ServerState) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(8)))?;
    stream.set_write_timeout(Some(Duration::from_secs(8)))?;
    let mut reader = BufReader::new(stream);
    let Some((method, target, body)) = read_request(&mut reader)? else { return Ok(()) };
    let mut stream = reader.into_inner();
    let path = target.split('?').next().unwrap_or("/").to_string();
    let path = decode(&path);
    if method == "POST" {
        let (status, content_type, cache, resp) = post(state, &path, &body);
        return write_response(&mut stream, status, reason(status), &content_type, &cache, &resp);
    }
    if method != "GET" && method != "HEAD" {
        return write_response(&mut stream, 405, "Method Not Allowed", "text/plain; charset=utf-8", "no-store", b"method");
    }
    let (status, content_type, cache, resp) = route(state, &path);
    if method == "HEAD" {
        return write_response(&mut stream, status, reason(status), &content_type, &cache, b"");
    }
    write_response(&mut stream, status, reason(status), &content_type, &cache, &resp)
}

fn read_request(reader: &mut BufReader<std::os::unix::net::UnixStream>) -> io::Result<Option<(String, String, Vec<u8>)>> {
    let mut first = String::new();
    if reader.read_line(&mut first)? == 0 {
        return Ok(None);
    }
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some((key, value)) = trimmed.split_once(':') {
            if key.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    if content_length > 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "body too large"));
    }
    let mut body = vec![0; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body)?;
    }
    Ok(Some((method, target, body)))
}

fn post(state: &ServerState, path: &str, body: &[u8]) -> (u16, String, String, Vec<u8>) {
    let json = "application/json; charset=utf-8".to_string();
    match path {
        "/api/config" => save_config(state, body),
        "/api/pick" => (200, json, "no-store".into(), begin_pick(state, body)),
        "/api/raise" => {
            OPEN_WINDOW.store(true, Ordering::Release);
            (200, json, "no-store".into(), br#"{"ok":true}"#.to_vec())
        }
        _ => (404, "text/plain; charset=utf-8".into(), "no-store".into(), b"not found".to_vec()),
    }
}

fn save_config(state: &ServerState, body: &[u8]) -> (u16, String, String, Vec<u8>) {
    let json = "application/json; charset=utf-8".to_string();
    let parsed: serde_json::Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => {
            let body = serde_json::json!({ "error": "无效的配置" }).to_string().into_bytes();
            return (400, json, "no-store".into(), body);
        }
    };
    let hold = parsed.get("etf_hold_dir").and_then(|v| v.as_str()).unwrap_or("").trim();
    let kline = parsed.get("kline_dir").and_then(|v| v.as_str()).unwrap_or("").trim();
    let mut cfg = state.config.lock().clone();
    cfg.etf_hold_dir = PathBuf::from(hold);
    cfg.kline_dir = PathBuf::from(kline);
    if let Some(notify) = parsed.get("notify") {
        match serde_json::from_value::<crate::config::NotifySettings>(notify.clone()) {
            Ok(n) => cfg.notify = n,
            Err(err) => {
                let body = serde_json::json!({ "error": format!("通知配置无效: {err}") })
                    .to_string()
                    .into_bytes();
                return (400, json, "no-store".into(), body);
            }
        }
    }
    if let Some(menu) = parsed.get("menu") {
        match serde_json::from_value::<crate::config::MenuSettings>(menu.clone()) {
            Ok(m) => cfg.menu = m,
            Err(err) => {
                let body = serde_json::json!({ "error": format!("菜单配置无效: {err}") })
                    .to_string()
                    .into_bytes();
                return (400, json, "no-store".into(), body);
            }
        }
    }
    cfg.normalize();
    if let Err(err) = cfg.save() {
        let body = serde_json::json!({ "error": err.to_string() }).to_string().into_bytes();
        return (500, json, "no-store".into(), body);
    }
    *state.config.lock() = cfg.clone();
    if let Some(refresh) = &state.refresh {
        refresh.request();
    }
    (200, json, "no-store".into(), config_body(&cfg))
}

fn quotes_body(state: &ServerState) -> Vec<u8> {
    let (status, rows) = state.quotes.as_ref().map(|feed| feed.snapshot()).unwrap_or_default();
    let quotes: Vec<_> = rows
        .iter()
        .map(|q| {
            serde_json::json!({
                "code": q.code,
                "name": q.name,
                "price": q.price,
                "pct": q.pct,
                "kdj_k": q.kdj_k,
            })
        })
        .collect();
    serde_json::json!({ "status": status, "quotes": quotes }).to_string().into_bytes()
}

fn config_body(cfg: &AppConfig) -> Vec<u8> {
    serde_json::json!({
        "etf_hold_dir": cfg.etf_hold_dir.display().to_string(),
        "kline_dir": cfg.kline_dir.display().to_string(),
        "config_path": config::config_file().display().to_string(),
        "notify": cfg.notify,
        "menu": cfg.menu,
    })
    .to_string()
    .into_bytes()
}

fn begin_pick(state: &ServerState, body: &[u8]) -> Vec<u8> {
    let parsed: serde_json::Value = serde_json::from_slice(body).unwrap_or(serde_json::Value::Null);
    let start = parsed.get("start").and_then(|v| v.as_str()).unwrap_or("").to_string();
    {
        let mut pick = state.pick.lock();
        if matches!(*pick, PickState::Pending) {
            return serde_json::json!({ "status": "pending" }).to_string().into_bytes();
        }
        *pick = PickState::Pending;
    }
    schedule_folder_pick(&start, Arc::clone(&state.pick));
    serde_json::json!({ "status": "pending" }).to_string().into_bytes()
}

fn pick_status(state: &ServerState) -> Vec<u8> {
    let mut pick = state.pick.lock();
    match std::mem::replace(&mut *pick, PickState::Idle) {
        PickState::Pending => {
            *pick = PickState::Pending;
            serde_json::json!({ "status": "pending" }).to_string().into_bytes()
        }
        PickState::Done(path) => serde_json::json!({ "status": "done", "path": path }).to_string().into_bytes(),
        PickState::Idle => serde_json::json!({ "status": "idle", "path": null }).to_string().into_bytes(),
    }
}

struct PickCtx {
    slot: Arc<Mutex<PickState>>,
}

extern "C" fn on_folder_picked(path: *const i8, ctx: *mut std::ffi::c_void) {
    let ctx = unsafe { Box::from_raw(ctx.cast::<PickCtx>()) };
    let text = if path.is_null() {
        None
    } else {
        let raw = unsafe { CStr::from_ptr(path) }.to_string_lossy().into_owned();
        if raw.is_empty() { None } else { Some(raw) }
    };
    *ctx.slot.lock() = PickState::Done(text);
}

fn schedule_folder_pick(start: &str, slot: Arc<Mutex<PickState>>) {
    #[cfg(target_os = "macos")]
    {
        let c_start = std::ffi::CString::new(start).unwrap_or_else(|_| std::ffi::CString::new("").unwrap());
        let ctx = Box::into_raw(Box::new(PickCtx { slot }));
        unsafe {
            unsafe extern "C" {
                fn etfPickFolderAsync(
                    start: *const i8,
                    callback: extern "C" fn(*const i8, *mut std::ffi::c_void),
                    ctx: *mut std::ffi::c_void,
                );
            }
            etfPickFolderAsync(c_start.as_ptr(), on_folder_picked, ctx.cast());
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = start;
        *slot.lock() = PickState::Done(None);
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Error",
        _ => "Error",
    }
}

fn route(state: &ServerState, path: &str) -> (u16, String, String, Vec<u8>) {
    let json = "application/json; charset=utf-8";
    if path == "/api/quotes" {
        return (200, json.into(), "no-store".into(), quotes_body(state));
    }
    if path == "/chart.js" {
        return (200, "text/javascript; charset=utf-8".into(), "public, max-age=86400".into(), CHART_JS.to_vec());
    }
    let cfg = state.config.lock().clone();
    if path == "/api/config" {
        return (200, json.into(), "no-store".into(), config_body(&cfg));
    }
    if path == "/api/pick" {
        return (200, json.into(), "no-store".into(), pick_status(state));
    }
    let page = match path {
        "/" | "/index.html" => Some(HOLDINGS_HTML),
        "/history.html" => Some(HISTORY_HTML),
        "/kline.html" => Some(KLINE_HTML),
        "/signal.html" => Some(SIGNAL_HTML),
        "/backtest.html" => Some(BACKTEST_HTML),
        "/settings.html" => Some(SETTINGS_HTML),
        _ => None,
    };
    if let Some(html) = page {
        return (200, "text/html; charset=utf-8".into(), "no-cache".into(), html.as_bytes().to_vec());
    }
    if path == "/etf_hold/index.json" {
        let body = index_json(&cfg);
        return (200, "application/json; charset=utf-8".into(), "no-store".into(), body);
    }
    if path == "/etf_hold.json" {
        return read_file(&cfg.etf_hold_json(), "no-cache");
    }
    if let Some(rest) = path.strip_prefix("/etf_hold/") {
        return read_under(&cfg.etf_hold_folder(), rest);
    }
    if let Some(rest) = path.strip_prefix("/kline/") {
        return read_under(&cfg.kline_dir, rest);
    }
    missing()
}

fn index_json(cfg: &AppConfig) -> Vec<u8> {
    let mut dates = Vec::new();
    let dir = cfg.etf_hold_folder();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name == "index.json" {
                continue;
            }
            let Some(stem) = name.strip_suffix(".json") else { continue };
            if stem.len() == 10 && stem.as_bytes().get(4) == Some(&b'-') && stem.as_bytes().get(7) == Some(&b'-') {
                dates.push(stem.to_string());
            }
        }
    }
    dates.sort();
    serde_json::json!({ "dates": dates }).to_string().into_bytes()
}

fn read_under(root: &Path, rel: &str) -> (u16, String, String, Vec<u8>) {
    match safe_join(root, rel) {
        Some(file) => read_ready(&file, "no-cache"),
        None => missing(),
    }
}

fn read_file(path: &Path, cache: &str) -> (u16, String, String, Vec<u8>) {
    match path.canonicalize() {
        Ok(file) if file.is_file() => read_ready(&file, cache),
        _ => missing(),
    }
}

fn read_ready(path: &Path, cache: &str) -> (u16, String, String, Vec<u8>) {
    match fs::read(path) {
        Ok(body) => {
            let kind = content_type(path);
            (200, kind, cache.to_string(), body)
        }
        Err(_) => missing(),
    }
}

fn missing() -> (u16, String, String, Vec<u8>) {
    (404, "text/plain; charset=utf-8".into(), "no-store".into(), b"not found".to_vec())
}

fn content_type(path: &Path) -> String {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    match ext {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
    .to_string()
}

fn safe_join(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = root.to_path_buf();
    for part in rel.split(['/', '\\']) {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        out.push(part);
    }
    let root = root.canonicalize().ok()?;
    let file = out.canonicalize().ok()?;
    if file.is_file() && file.starts_with(&root) {
        Some(file)
    } else {
        None
    }
}

fn decode(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn write_response(
    stream: &mut impl Write,
    status: u16,
    reason: &str,
    content_type: &str,
    cache: &str,
    body: &[u8],
) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: {cache}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()
}

pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

pub fn exchange(socket: &Path, method: &str, target: &str, body: &[u8]) -> io::Result<HttpResponse> {
    let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(Duration::from_secs(180)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let head = format!(
        "{method} {target} HTTP/1.1\r\nHost: local\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line)?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(502);
    let mut headers = Vec::new();
    let mut content_length = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_string();
            let value = v.trim().to_string();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = value.parse().ok();
            }
            headers.push((key, value));
        }
    }
    let mut resp_body = Vec::new();
    if let Some(n) = content_length {
        resp_body.resize(n, 0);
        reader.read_exact(&mut resp_body)?;
    } else {
        reader.read_to_end(&mut resp_body)?;
    }
    Ok(HttpResponse { status, headers, body: resp_body })
}

pub fn request_target(uri: &str) -> String {
    if let Some(rest) = uri.split_once("://").map(|(_, rest)| rest) {
        if let Some(path) = rest.find('/') {
            let target = &rest[path..];
            if !target.is_empty() {
                return target.to_string();
            }
        } else if !rest.is_empty() {
            return format!("/{rest}");
        }
    }
    if uri.starts_with('/') {
        uri.to_string()
    } else {
        "/".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_config() -> AppConfig {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let root = root.canonicalize().expect("repo root");
        AppConfig {
            etf_hold_dir: root.clone(),
            kline_dir: root.join("kline"),
            port: 18765,
            notify: crate::config::NotifySettings::default(),
            menu: crate::config::MenuSettings::default(),
        }
    }

    #[test]
    fn serves_html_and_hold_index() {
        let dir = std::env::temp_dir().join(format!("10etf-uds-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let socket = dir.join("http.sock");
        let _server = UdsServer::start_at(socket.clone(), Arc::new(Mutex::new(sample_config())), None, None).unwrap();
        let page = exchange(&socket, "GET", "/history.html", b"").unwrap();
        assert_eq!(page.status, 200);
        let text = String::from_utf8_lossy(&page.body);
        assert!(text.contains("10etf-desktop"), "{text:.80}");
        assert!(text.contains("历史持仓"), "{text:.80}");
        assert!(text.contains("分 ETF 成本与市值"));
        assert!(!text.contains("<nav"));
        assert!(!text.contains("<dialog"));
        let signal = exchange(&socket, "GET", "/signal.html", b"").unwrap();
        assert_eq!(signal.status, 200);
        let signal_text = String::from_utf8_lossy(&signal.body);
        assert!(signal_text.contains("content=\"signal\""));
        assert!(signal_text.contains("买卖区间"));
        assert!(!signal_text.contains("<nav"));
        assert!(!signal_text.contains("<dialog"));
        let chart = exchange(&socket, "GET", "/chart.js", b"").unwrap();
        assert_eq!(chart.status, 200);
        assert!(chart.body.starts_with(b"/**"));
        let foreign = exchange(&socket, "GET", "/nav.css", b"").unwrap();
        assert_eq!(foreign.status, 404);
        let index = exchange(&socket, "GET", "/etf_hold/index.json", b"").unwrap();
        assert_eq!(index.status, 200);
        assert!(String::from_utf8_lossy(&index.body).contains("dates"));
        let blocked = exchange(&socket, "GET", "/kline/../history.html", b"").unwrap();
        assert_eq!(blocked.status, 404);
        let home = exchange(&socket, "GET", "/index.html", b"").unwrap();
        assert_eq!(home.status, 200);
        assert!(String::from_utf8_lossy(&home.body).contains("content=\"holdings\""));
        let pick = exchange(&socket, "GET", "/api/pick", b"").unwrap();
        assert_eq!(pick.status, 200);
        assert!(String::from_utf8_lossy(&pick.body).contains("idle"));
        let quotes = exchange(&socket, "GET", "/api/quotes", b"").unwrap();
        assert_eq!(quotes.status, 200);
        assert!(String::from_utf8_lossy(&quotes.body).contains("\"quotes\""));
        let settings = exchange(&socket, "GET", "/settings.html", b"").unwrap();
        assert_eq!(settings.status, 200);
        let settings_text = String::from_utf8_lossy(&settings.body);
        assert!(settings_text.contains("content=\"settings\""));
        assert!(settings_text.contains("条件通知"));
        assert!(settings_text.contains("notify-enabled"));
        assert!(settings_text.contains("notify-active-start"));
        assert!(settings_text.contains("notify-active-end"));
        assert!(settings_text.contains("通知时间段"));
        assert!(settings_text.contains("菜单栏今日涨幅"));
        assert!(settings_text.contains("menu-etfs"));
        let cfg_file = dir.join("config.json");
        unsafe { std::env::set_var("TEN_ETF_CONFIG", &cfg_file) };
        let saved = exchange(
            &socket,
            "POST",
            "/api/config",
            br#"{"etf_hold_dir":"/tmp/hold","kline_dir":"/tmp/kline","notify":{"enabled":true,"active_start":"09:30","active_end":"15:00","rules":[{"id":"r1","code":"561580","enabled":true,"metric":"k","op":"lt","value":20,"cooldown_secs":300}]},"menu":{"hidden":["561580"]}}"#,
        )
        .unwrap();
        unsafe { std::env::remove_var("TEN_ETF_CONFIG") };
        assert_eq!(saved.status, 200, "{}", String::from_utf8_lossy(&saved.body));
        let saved_text = String::from_utf8_lossy(&saved.body);
        assert!(saved_text.contains("/tmp/kline"));
        assert!(saved_text.contains("\"enabled\":true"));
        assert!(saved_text.contains("\"active_start\":\"09:30\""));
        assert!(saved_text.contains("\"active_end\":\"15:00\""));
        assert!(saved_text.contains("\"metric\":\"k\""));
        assert!(saved_text.contains("\"op\":\"lt\""));
        assert!(saved_text.contains("\"hidden\""));
        assert!(saved_text.contains("561580"));
        let _ = fs::remove_file(&socket);
        let _ = fs::remove_file(&cfg_file);
    }
}
