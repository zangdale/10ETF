//! 10ETF tray + GPUI 窗口。页面由 WebView 加载 UDS 上的 HTML。

mod alerts;
mod config;
mod data;
mod icon;
mod quotes;
mod server;
mod ui;
mod webview;

use std::fs;
use std::os::unix::io::AsRawFd;
use std::sync::Arc;

use gpui::{Action, App, Global, MenuItem, NoAction, QuitMode, actions};
use gpui_tray::Tray;

use crate::data::load_hold;
use crate::quotes::{AppState, QuoteRow, day_pnl_for_amount, start_polling};
use crate::server::UdsServer;
use crate::ui::{PageKind, open_app_window};

actions!(ten_etf, [RefreshQuotes, OpenApp, Quit]);

#[derive(Clone, PartialEq, Action)]
#[action(namespace = ten_etf, no_json)]
struct OpenQuote {
    idx: usize,
}

#[derive(Clone, PartialEq, Action)]
#[action(namespace = ten_etf, no_json)]
struct OpenIndex {
    idx: usize,
}

struct TrayHandle(Tray);
impl Global for TrayHandle {}

const ROW_MARK: &str = "\u{200b}";

fn claim_single_instance() -> bool {
    let Some(dir) = dirs::config_dir().map(|path| path.join("10ETF")) else {
        return true;
    };
    if fs::create_dir_all(&dir).is_err() {
        return true;
    }
    let Ok(file) = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(dir.join("instance.lock"))
    else {
        return true;
    };
    let fd = file.as_raw_fd();
    let locked = unsafe { flock(fd, 2 | 4) } == 0;
    if locked {
        // 进程退出时由系统释放，锁要一直占着。
        std::mem::forget(file);
    }
    locked
}

unsafe extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

fn activate_other_instance() {
    #[cfg(target_os = "macos")]
    unsafe {
        unsafe extern "C" {
            fn etfActivateOtherInstance();
        }
        etfActivateOtherInstance();
    }
}

fn install_menu_colors() {
    #[cfg(target_os = "macos")]
    unsafe {
        unsafe extern "C" {
            fn installMenuTitleColor();
        }
        installMenuTitleColor();
    }
}

fn main() {
    if !claim_single_instance() {
        eprintln!("10ETF 已在运行");
        server::ping_open_window();
        activate_other_instance();
        return;
    }
    install_menu_colors();
    let app = gpui_platform::application().with_quit_mode(QuitMode::Explicit);
    app.on_reopen(|cx| open_app_window(cx, PageKind::Holdings));
    app.run(|cx: &mut App| {
            if let Err(err) = setup(cx) {
                eprintln!("启动失败: {err:#}");
                cx.quit();
            }
        });
}

fn setup(cx: &mut App) -> anyhow::Result<()> {
    cx.set_quit_mode(QuitMode::Explicit);
    ui::install_dock_icon();
    // 只有窗口开着才出现在程序坞；关掉窗口后回到菜单栏应用。
    std::mem::forget(cx.on_window_closed(|cx, _| {
        ui::clear_open_window_if_gone(cx);
        if cx.windows().is_empty() {
            ui::set_dock_visible(false);
        }
    }));
    ui::set_dock_visible(false);
    let config = config::AppConfig::load();
    let state = start_polling(config);
    let refresh = state.refresh.clone();
    let feed = state.feed();
    match UdsServer::start(Arc::clone(&state.config), refresh, feed) {
        Ok(server) => cx.set_global(server),
        Err(err) => eprintln!("UDS 服务启动失败: {err:#}"),
    }
    cx.set_global(state);

    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(80))
                .await;
            if !server::take_open_window() {
                continue;
            }
            let _ = cx.update(|cx| open_app_window(cx, PageKind::Holdings));
        }
    })
    .detach();

    cx.on_action(on_refresh)
        .on_action(on_open_app)
        .on_action(on_quit)
        .on_action(on_open_quote)
        .on_action(on_open_index);

    let tray = Tray::builder()
        .icon(icon::tray_icon()?)
        .tooltip("10ETF")
        .menu(build_menu)
        .build(cx)?;
    cx.set_global(TrayHandle(tray));

    // 定时刷新菜单
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(15))
                .await;
            let _ = cx.update(|cx| {
                let tip = cx.try_global::<AppState>().map(|s| s.tooltip());
                let tray = cx.try_global::<TrayHandle>().map(|t| t.0.clone());
                if let (Some(tip), Some(tray)) = (tip, tray) {
                    let _ = tray.set_tooltip(Some(tip), cx);
                    let _ = tray.refresh_menu(cx);
                }
            });
        }
    })
    .detach();

    // 首轮行情写入后再刷菜单
    cx.spawn(async move |cx| {
        for delay_ms in [500_u64, 1500, 3000, 6000] {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(delay_ms))
                .await;
            let _ = cx.update(|cx| {
                let tip = cx.try_global::<AppState>().map(|s| s.tooltip());
                let tray = cx.try_global::<TrayHandle>().map(|t| t.0.clone());
                if let Some(tray) = tray {
                    let _ = tray.refresh_menu(cx);
                    if let Some(tip) = tip {
                        let _ = tray.set_tooltip(Some(tip), cx);
                    }
                }
            });
        }
    })
    .detach();

    println!("10ETF 已在菜单栏，点击图标查看持仓汇总");
    Ok(())
}

fn build_menu(cx: &mut App) -> Vec<MenuItem> {
    let state = cx.global::<AppState>();
    let quotes = state.quotes();
    let indices = state.indices();
    let status = state.status_line();
    let summary = state.holdings_summary_line();
    let cfg = state.config.lock().clone();
    let hidden = cfg.menu_hidden_set();
    let hold_amounts = load_hold(&cfg)
        .ok()
        .map(|hold| {
            hold.items
                .into_iter()
                .map(|it| (it.code, it.amount))
                .collect::<std::collections::HashMap<_, _>>()
        })
        .unwrap_or_default();

    let mut items = Vec::new();
    items.push(MenuItem::action("打开主页面", OpenApp));
    items.push(MenuItem::separator());
    items.push(MenuItem::action(summary, NoAction).disabled(true));

    let visible: Vec<_> = quotes
        .iter()
        .filter(|q| !hidden.contains(&q.code))
        .take(16)
        .collect();
    if quotes.is_empty() {
        let title = if status.is_empty() {
            "正在获取行情…".to_string()
        } else {
            status.clone()
        };
        items.push(MenuItem::action(title, NoAction).disabled(true));
    } else if visible.is_empty() {
        items.push(MenuItem::action("已全部隐藏（可在设置中开启）", NoAction).disabled(true));
    } else {
        for (i, q) in visible.into_iter().enumerate() {
            let amount = hold_amounts.get(&q.code).copied();
            items.push(MenuItem::action(
                row_title(i + 1, q, amount),
                OpenQuote { idx: i },
            ));
        }
    }

    items.push(MenuItem::separator());
    let mut index_items = Vec::new();
    if indices.is_empty() {
        index_items.push(MenuItem::action("…", NoAction).disabled(true));
    } else {
        for (i, q) in indices.iter().enumerate() {
            index_items.push(MenuItem::action(
                format!(
                    "{ROW_MARK}{}{ROW_MARK}{}\t{}",
                    quotes::xueqiu_symbol_url(&q.code),
                    q.name,
                    format_pct_or_dash(q.pct)
                ),
                OpenIndex { idx: i },
            ));
        }
    }
    items.push(MenuItem::submenu(gpui::Menu::new("大盘").items(index_items)));
    items.push(MenuItem::separator());

    let status_title = if status.is_empty() {
        "正在获取行情…".to_string()
    } else {
        status
    };
    items.push(MenuItem::action(status_title, NoAction).disabled(true));
    items.push(MenuItem::action("刷新", RefreshQuotes));
    items.push(MenuItem::action("退出", Quit));
    items
}

fn row_title(rank: usize, q: &QuoteRow, hold_amount: Option<f64>) -> String {
    // 三处 \t：溢价/K 居中，涨幅与今日金额靠右（见 menu_color.m）。
    // 链接夹在两个零宽字符之间，只用于点击跳转，不显示。
    let day_pnl = hold_amount.and_then(|amount| day_pnl_for_amount(amount, q));
    format!(
        "{ROW_MARK}{}{ROW_MARK}{rank:>2}  {}\t{} {}\t{}\t{}",
        quotes::xueqiu_url(&q.code),
        q.name,
        format_pct_field(q.premium),
        format_k(q.kdj_k),
        format_pct_field(q.pct),
        format_day_pnl_field(day_pnl)
    )
}

fn format_pct_or_dash(v: Option<f64>) -> String {
    format_pct_field(v)
}

fn format_day_pnl_field(v: Option<f64>) -> String {
    match v {
        Some(v) if v.is_finite() => {
            let r = (v * 100.0).round() / 100.0;
            if r == 0.0 {
                "0.00".into()
            } else if r > 0.0 {
                format!("+{r:.2}")
            } else {
                format!("{r:.2}")
            }
        }
        _ => "—".into(),
    }
}

fn format_pct_field(v: Option<f64>) -> String {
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

fn format_k(v: Option<f64>) -> String {
    match v {
        Some(v) => format!("K{:.1}", (v * 10.0).round() / 10.0),
        None => "K—".into(),
    }
}

fn on_refresh(_: &RefreshQuotes, cx: &mut App) {
    if let Some(state) = cx.try_global::<AppState>() {
        state.refresh.request();
    }
    if let Some(tray) = cx.try_global::<TrayHandle>().map(|t| t.0.clone()) {
        let _ = tray.refresh_menu(cx);
    }
}

fn on_open_app(_: &OpenApp, cx: &mut App) {
    open_page(cx, PageKind::Holdings);
}

fn open_page(cx: &mut App, page: PageKind) {
    open_app_window(cx, page);
}

fn on_quit(_: &Quit, cx: &mut App) {
    if let Some(handle) = cx.try_global::<TrayHandle>().map(|t| t.0.clone()) {
        let _ = handle.close(cx);
    }
    cx.quit();
}

fn on_open_quote(_: &OpenQuote, _: &mut App) {}

fn on_open_index(_: &OpenIndex, _: &mut App) {}
