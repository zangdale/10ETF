//! 用系统 WebView 展示 UDS 服务上的 HTML 页面。

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use gpui::{App, Bounds, Context, Entity, IntoElement, Pixels, Render, Window, canvas, div, prelude::*};
use wry::dpi::{LogicalPosition, LogicalSize, Position, Size};
use wry::{NewWindowResponse, Rect, WebView, WebViewBuilder};

use crate::server;

pub enum HtmlNav {
    Opened(&'static str),
}

pub struct HtmlPane {
    web: WebView,
    current: Option<String>,
    visible: bool,
    bounds: Option<(i32, i32, i32, i32)>,
}

pub fn attach(
    window: &mut Window,
    cx: &mut App,
    socket: PathBuf,
) -> anyhow::Result<(Entity<HtmlPane>, Receiver<HtmlNav>)> {
    let (tx, rx) = mpsc::channel();
    let nav = tx;
    let bridge = socket;
    let web = WebViewBuilder::new()
        .with_visible(false)
        .with_bounds(Rect {
            position: Position::Logical(LogicalPosition::new(0.0, 0.0)),
            size: Size::Logical(LogicalSize::new(1.0, 1.0)),
        })
        .with_custom_protocol("etf".into(), move |_id, request| proxy(&bridge, request))
        .with_navigation_handler(move |url| on_navigate(&nav, url))
        .with_new_window_req_handler(|url, _features| {
            let _ = open::that(url);
            NewWindowResponse::Deny
        })
        .build_as_child(window)
        .map_err(|err| anyhow::anyhow!("创建 WebView 失败: {err}"))?;
    let pane = cx.new(|_| HtmlPane {
        web,
        current: None,
        visible: false,
        bounds: None,
    });
    Ok((pane, rx))
}
impl HtmlPane {
    pub fn sync(&mut self, file: Option<&str>, reload: bool) {
        match file {
            Some(file) => {
                let switched = self.current.as_deref() != Some(file);
                if switched || reload {
                    self.current = Some(file.to_string());
                    let url = format!("etf://local/{file}");
                    if self.web.load_url(&url).is_err() {
                        self.current = None;
                    }
                }
                if !self.visible {
                    let _ = self.web.set_visible(true);
                    let _ = self.web.focus();
                    self.visible = true;
                    self.bounds = None;
                }
            }
            None => {
                if self.visible {
                    let _ = self.web.set_visible(false);
                    let _ = self.web.focus_parent();
                    self.visible = false;
                    self.current = None;
                    self.bounds = None;
                }
            }
        }
    }

    pub fn refresh_in_place(&self) {
        let _ = self.web.evaluate_script(
            r#"(() => {
  const spots = [];
  const seen = new Set();
  const consider = (el) => {
    if (!el || seen.has(el)) return;
    seen.add(el);
    if (el.scrollTop > 0 || el.scrollLeft > 0) spots.push([el, el.scrollLeft, el.scrollTop]);
  };
  consider(document.scrollingElement);
  consider(document.documentElement);
  consider(document.body);
  document.querySelectorAll("*").forEach(consider);
  const restore = () => {
    for (const [el, x, y] of spots) {
      if (el.isConnected) {
        el.scrollLeft = x;
        el.scrollTop = y;
      }
    }
  };
  const done = () => {
    restore();
    requestAnimationFrame(() => {
      restore();
      requestAnimationFrame(restore);
    });
  };
  try {
    const job = window.etfRefresh ? window.etfRefresh() : null;
    Promise.resolve(job).then(done, done);
  } catch (err) {
    done();
  }
})()"#,
        );
    }

    pub fn acknowledge(&mut self, file: &str) {
        self.current = Some(file.to_string());
        self.visible = true;
    }

    fn apply_bounds(&mut self, bounds: Bounds<Pixels>) {
        if !self.visible {
            return;
        }
        let x = f64::from(bounds.origin.x.as_f32());
        let y = f64::from(bounds.origin.y.as_f32());
        let w = f64::from(bounds.size.width.as_f32());
        let h = f64::from(bounds.size.height.as_f32());
        if w < 2.0 || h < 2.0 {
            return;
        }
        let next = (x.round() as i32, y.round() as i32, w.round() as i32, h.round() as i32);
        if self.bounds == Some(next) {
            return;
        }
        self.bounds = Some(next);
        let _ = self.web.set_bounds(Rect {
            position: Position::Logical(LogicalPosition::new(x, y)),
            size: Size::Logical(LogicalSize::new(w, h)),
        });
    }
}

impl Render for HtmlPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        div().size_full().child(
            canvas(
                move |bounds, _, cx| {
                    let _ = this.update(cx, |pane, _| pane.apply_bounds(bounds));
                },
                |_, _, _, _| {},
            )
            .size_full(),
        )
    }
}

fn on_navigate(tx: &Sender<HtmlNav>, url: String) -> bool {
    if url.starts_with("about:") {
        return true;
    }
    if url.starts_with("etf:") {
        if let Some(file) = html_file_of(&url) {
            let _ = tx.send(HtmlNav::Opened(file));
            return true;
        }
        return true;
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        let _ = open::that(url);
        return false;
    }
    true
}

fn html_file_of(url: &str) -> Option<&'static str> {
    let path = url.split('?').next().unwrap_or(url);
    if path.ends_with("/history.html") {
        Some("history.html")
    } else if path.ends_with("/kline.html") {
        Some("kline.html")
    } else if path.ends_with("/signal.html") {
        Some("signal.html")
    } else if path.ends_with("/backtest.html") {
        Some("backtest.html")
    } else if path.ends_with("/settings.html") {
        Some("settings.html")
    } else if path.ends_with("/index.html") || path.ends_with("etf://local/") || path.ends_with("etf://local") {
        Some("index.html")
    } else {
        None
    }
}

fn proxy(socket: &std::path::Path, request: wry::http::Request<Vec<u8>>) -> wry::http::Response<Cow<'static, [u8]>> {
    let target = server::request_target(&request.uri().to_string());
    let method = request.method().as_str();
    match server::exchange(socket, method, &target, request.body()) {
        Ok(resp) => {
            let mut builder = wry::http::Response::builder().status(resp.status);
            for (key, value) in resp.headers {
                if key.eq_ignore_ascii_case("connection") || key.eq_ignore_ascii_case("content-length") {
                    continue;
                }
                builder = builder.header(key, value);
            }
            builder
                .body(Cow::Owned(resp.body))
                .unwrap_or_else(|_| plain(502, "bad response"))
        }
        Err(err) => plain(502, &format!("uds: {err}")),
    }
}

fn plain(status: u16, text: &str) -> wry::http::Response<Cow<'static, [u8]>> {
    wry::http::Response::builder()
        .status(status)
        .header("content-type", "text/plain; charset=utf-8")
        .body(Cow::Owned(text.as_bytes().to_vec()))
        .unwrap_or_else(|_| wry::http::Response::new(Cow::Owned(Vec::new())))
}
