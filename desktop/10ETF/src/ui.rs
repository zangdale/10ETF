//! GPUI 窗口：顶部切换页面，内容由 WebView 展示程序内 HTML。

use std::sync::mpsc::Receiver;

use gpui::{
    App, AppContext, Bounds, Context, Div, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled,
    Window, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, prelude::FluentBuilder, px,
    rgb, size,
};

use crate::server::UdsServer;
use crate::webview::{self, HtmlNav, HtmlPane};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PageKind {
    Holdings,
    History,
    Kline,
    Signal,
    Backtest,
    Settings,
}

impl PageKind {
    fn label(self) -> &'static str {
        match self {
            Self::Holdings => "持仓",
            Self::History => "历史",
            Self::Kline => "K线",
            Self::Signal => "买卖区间",
            Self::Backtest => "回测",
            Self::Settings => "设置",
        }
    }

    fn html_file(self) -> Option<&'static str> {
        match self {
            Self::Holdings => Some("index.html"),
            Self::History => Some("history.html"),
            Self::Kline => Some("kline.html"),
            Self::Signal => Some("signal.html"),
            Self::Backtest => Some("backtest.html"),
            Self::Settings => Some("settings.html"),
        }
    }

    fn from_html(file: &str) -> Option<Self> {
        match file {
            "index.html" => Some(Self::Holdings),
            "history.html" => Some(Self::History),
            "kline.html" => Some(Self::Kline),
            "signal.html" => Some(Self::Signal),
            "backtest.html" => Some(Self::Backtest),
            "settings.html" => Some(Self::Settings),
            _ => None,
        }
    }
}

pub struct AppWindow {
    focus: FocusHandle,
    page: PageKind,
    message: SharedString,
    html: Option<Entity<HtmlPane>>,
    nav_rx: Option<Receiver<HtmlNav>>,
}

impl AppWindow {
    pub fn new(
        page: PageKind,
        html: Option<Entity<HtmlPane>>,
        nav_rx: Option<Receiver<HtmlNav>>,
        html_error: String,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus: cx.focus_handle(),
            page,
            message: html_error.into(),
            html,
            nav_rx,
        }
    }

    pub fn set_page(&mut self, page: PageKind, cx: &mut Context<Self>) {
        self.page = page;
        self.message = "".into();
        cx.notify();
    }

    fn reload_page(&mut self, cx: &mut Context<Self>) {
        if let Some(pane) = &self.html {
            pane.update(cx, |pane, _| pane.refresh_in_place());
        }
    }

    fn drain_nav(&mut self, cx: &mut Context<Self>) {
        let events: Vec<HtmlNav> = match &self.nav_rx {
            Some(rx) => {
                let mut events = Vec::new();
                while let Ok(ev) = rx.try_recv() {
                    events.push(ev);
                }
                events
            }
            None => return,
        };
        for ev in events {
            match ev {
                HtmlNav::Opened(file) => {
                    let Some(page) = PageKind::from_html(file) else { continue };
                    self.page = page;
                    if let Some(pane) = &self.html {
                        let _ = pane.update(cx, |pane, _| pane.acknowledge(file));
                    }
                }
            }
        }
    }

}

impl Focusable for AppWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AppWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drain_nav(cx);
        let file = self.page.html_file();
        if let Some(pane) = &self.html {
            let _ = pane.update(cx, |pane, _| pane.sync(file, false));
        }
        let page = self.page;
        div()
            .id("app-root")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x0a0e17))
            .text_color(rgb(0xe8edf5))
            .text_sm()
            .child(self.topbar(page, cx))
            .child(self.html_host())
    }
}

impl AppWindow {
    fn topbar(&self, page: PageKind, cx: &mut Context<Self>) -> Div {
        let pages = [
            PageKind::Holdings,
            PageKind::History,
            PageKind::Kline,
            PageKind::Signal,
            PageKind::Backtest,
            PageKind::Settings,
        ];
        let mut bar = div()
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .px_4()
            .py_2()
            .bg(rgb(0x111827))
            .border_b_1()
            .border_color(rgb(0x1e2d45))
            .child(
                div()
                    .pr_3()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(0xc9a84c))
                    .child("10ETF"),
            );
        for p in pages {
            let active = page == p;
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("nav-{}", p.label())))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .when(active, |d| d.bg(rgb(0x1a2234)).text_color(rgb(0xc9a84c)))
                    .when(!active, |d| {
                        d.hover(|s| s.bg(rgb(0x1a2234))).text_color(rgb(0x8896ab))
                    })
                    .child(p.label())
                    .on_click(cx.listener(move |this, _, _, cx| this.set_page(p, cx))),
            );
        }
        bar.child(div().flex_1()).child(
            div()
                .id("reload")
                .px_3()
                .py_1()
                .rounded_md()
                .bg(rgb(0x1a2234))
                .cursor_pointer()
                .child("刷新")
                .on_click(cx.listener(|this, _, _, cx| this.reload_page(cx))),
        )
    }

    fn html_host(&self) -> Div {
        if let Some(pane) = &self.html {
            div().flex_1().w_full().h_full().overflow_hidden().child(pane.clone())
        } else {
            div().flex_1().p_4().child(if self.message.is_empty() {
                "WebView 未就绪".to_string()
            } else {
                self.message.to_string()
            })
        }
    }
}

pub struct OpenWindow(pub WindowHandle<AppWindow>);
impl gpui::Global for OpenWindow {}

#[cfg(target_os = "macos")]
const DOCK_LOGO_PNG: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/logo.png"));

pub fn install_dock_icon() {
    #[cfg(target_os = "macos")]
    unsafe {
        unsafe extern "C" {
            fn etfSetDockIconPNG(data: *const u8, len: usize);
        }
        etfSetDockIconPNG(DOCK_LOGO_PNG.as_ptr(), DOCK_LOGO_PNG.len());
    }
}

pub fn set_dock_visible(visible: bool) {
    #[cfg(target_os = "macos")]
    unsafe {
        unsafe extern "C" {
            fn etfSetDockVisible(visible: i32);
        }
        etfSetDockVisible(i32::from(visible));
    }
}

fn focus_main_window() {
    #[cfg(target_os = "macos")]
    unsafe {
        unsafe extern "C" {
            fn etfFocusMainWindow();
        }
        etfFocusMainWindow();
    }
}

fn existing_app_windows(cx: &App) -> Vec<WindowHandle<AppWindow>> {
    let mut handles: Vec<WindowHandle<AppWindow>> = cx
        .windows()
        .into_iter()
        .filter_map(|handle| handle.downcast::<AppWindow>())
        .collect();
    if let Some(preferred) = cx.try_global::<OpenWindow>().map(|w| w.0) {
        if let Some(idx) = handles.iter().position(|h| *h == preferred) {
            handles.swap(0, idx);
        }
    }
    handles
}

fn raise_app_window(handle: WindowHandle<AppWindow>, page: PageKind, cx: &mut App) -> bool {
    if handle
        .update(cx, |view, window, cx| {
            view.set_page(page, cx);
            window.activate_window();
        })
        .is_err()
    {
        return false;
    }
    cx.set_global(OpenWindow(handle));
    cx.activate(true);
    focus_main_window();
    set_dock_visible(true);
    true
}

pub fn open_app_window(cx: &mut App, page: PageKind) {
    let existing = existing_app_windows(cx);
    if let Some(primary) = existing.first().copied() {
        for extra in existing.into_iter().skip(1) {
            let _ = extra.update(cx, |_, window, _| window.remove_window());
        }
        if raise_app_window(primary, page, cx) {
            return;
        }
    }

    let bounds = Bounds::centered(None, size(px(1180.), px(750.)), cx);
    let Ok(handle) = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("10ETF".into()),
                ..Default::default()
            }),
            window_min_size: Some(size(px(800.), px(520.))),
            kind: WindowKind::Normal,
            ..Default::default()
        },
        move |window, cx| {
            let (html, nav_rx, html_error) = match cx.try_global::<UdsServer>().map(|s| s.socket.clone()) {
                Some(socket) => match webview::attach(window, cx, socket) {
                    Ok((pane, rx)) => (Some(pane), Some(rx), String::new()),
                    Err(err) => (None, None, err.to_string()),
                },
                None => (None, None, "UDS 服务未启动".into()),
            };
            cx.new(|cx| AppWindow::new(page, html, nav_rx, html_error, cx))
        },
    ) else {
        return;
    };
    let _ = raise_app_window(handle, page, cx);
}

pub fn clear_open_window_if_gone(cx: &mut App) {
    let still_open = existing_app_windows(cx).into_iter().next();
    match still_open {
        Some(handle) => cx.set_global(OpenWindow(handle)),
        None => {
            if cx.has_global::<OpenWindow>() {
                cx.remove_global::<OpenWindow>();
            }
        }
    }
}
