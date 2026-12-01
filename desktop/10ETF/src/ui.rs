//! GPUI 原生页面：持仓 / 历史 / K线 / 回测 / 设置。

use std::collections::HashMap;
use std::ffi::CStr;
use std::path::PathBuf;
use std::time::Duration;

use chrono::Datelike;

use gpui::{
    App, AppContext, Bounds, ClipboardItem, Context, Div, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled,
    Window, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, prelude::FluentBuilder, px,
    rgb, size,
};

use crate::backtest::{BtPreset, BtResult, BtSpan, Freq, run as run_backtest};
use crate::chart::{line_chart, line_chart_h};
use crate::config::AppConfig;
use crate::data::{KlineBar, load_etfs, load_local_kline_bars};
use crate::hold::{HistoryPoint, Position, Snapshot, load_history, load_snapshot};
use crate::quotes::{self, AppState};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PageKind {
    Holdings,
    History,
    Kline,
    Backtest,
    Settings,
}

impl PageKind {
    fn label(self) -> &'static str {
        match self {
            Self::Holdings => "持仓",
            Self::History => "历史",
            Self::Kline => "K线",
            Self::Backtest => "回测",
            Self::Settings => "设置",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Code,
    Name,
    Amount,
    Price,
    Value,
    Cost,
    CostValue,
    Pnl,
    Pct,
    Weight,
    DayPct,
    DayPnl,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KRange {
    All,
    Ytd,
    Year,
    Month,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HistRange {
    All,
    Ytd,
    Year,
    Quarter,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditField {
    Root,
    Hold,
    Kline,
}

struct KlineSeries {
    code: String,
    name: String,
    bars: Vec<KlineBar>,
}

pub struct AppWindow {
    focus: FocusHandle,
    page: PageKind,
    snapshot: Option<Snapshot>,
    history: Vec<HistoryPoint>,
    kline: Vec<KlineSeries>,
    backtest: Option<BtResult>,
    freq: Freq,
    bt_span: BtSpan,
    bt_preset: BtPreset,
    k_range: KRange,
    k_selected: usize,
    hist_range: HistRange,
    sort_key: SortKey,
    sort_asc: bool,
    root_dir: String,
    hold_dir: String,
    kline_dir: String,
    editing: Option<EditField>,
    message: SharedString,
}

impl AppWindow {
    pub fn new(page: PageKind, cx: &mut Context<Self>) -> Self {
        let cfg = current_config(cx);
        let mut this = Self {
            focus: cx.focus_handle(),
            page,
            snapshot: None,
            history: Vec::new(),
            kline: Vec::new(),
            backtest: None,
            freq: Freq::Month,
            bt_span: BtSpan::Year1,
            bt_preset: BtPreset::Equal,
            k_range: KRange::Year,
            k_selected: 0,
            hist_range: HistRange::Year,
            sort_key: SortKey::Value,
            sort_asc: false,
            root_dir: cfg.root_dir.display().to_string(),
            hold_dir: cfg.etf_hold_dir.display().to_string(),
            kline_dir: cfg.kline_dir.display().to_string(),
            editing: None,
            message: SharedString::from(""),
        };
        this.reload(cx);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
        this
    }

    pub fn set_page(&mut self, page: PageKind, cx: &mut Context<Self>) {
        self.page = page;
        self.message = "".into();
        self.reload(cx);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let cfg = current_config(cx);
        self.message = "".into();
        match self.page {
            PageKind::Holdings => match load_snapshot(&cfg) {
                Ok(s) => self.snapshot = Some(s),
                Err(err) => self.message = err.to_string().into(),
            },
            PageKind::History => match load_history(&cfg) {
                Ok(rows) => self.history = rows,
                Err(err) => self.message = err.to_string().into(),
            },
            PageKind::Kline => self.load_kline(&cfg),
            PageKind::Backtest => match run_backtest(&cfg, self.freq, self.bt_span, self.bt_preset) {
                Ok(r) => self.backtest = Some(r),
                Err(err) => self.message = err.to_string().into(),
            },
            PageKind::Settings => {}
        }
        cx.notify();
    }

    fn load_kline(&mut self, cfg: &AppConfig) {
        match load_etfs(cfg) {
            Ok(etfs) => {
                if etfs.is_empty() {
                    self.message = "kline/info.json 为空".into();
                    return;
                }
                self.kline = etfs
                    .into_iter()
                    .map(|etf| {
                        let bars = load_local_kline_bars(cfg, &etf.code).unwrap_or_default();
                        KlineSeries {
                            code: etf.code,
                            name: etf.name,
                            bars,
                        }
                    })
                    .collect();
            }
            Err(err) => self.message = err.to_string().into(),
        }
    }

    fn save_settings(&mut self, cx: &mut Context<Self>) {
        let mut cfg = AppConfig {
            root_dir: PathBuf::from(&self.root_dir),
            etf_hold_dir: PathBuf::from(&self.hold_dir),
            kline_dir: PathBuf::from(&self.kline_dir),
            port: 0,
        };
        cfg.normalize();
        match cfg.save() {
            Ok(()) => {
                if let Some(state) = cx.try_global::<AppState>() {
                    state.update_config(cfg);
                    state.refresh.request();
                }
                self.message = "已保存，行情会按新的 kline 路径重新计算。".into();
            }
            Err(err) => self.message = format!("保存失败: {err:#}").into(),
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(field) = self.editing else { return };
        let buf = match field {
            EditField::Root => &mut self.root_dir,
            EditField::Hold => &mut self.hold_dir,
            EditField::Kline => &mut self.kline_dir,
        };
        let key = event.keystroke.key.as_str();
        let paste = (key == "v" || key == "V")
            && (event.keystroke.modifiers.platform || event.keystroke.modifiers.control);
        if paste {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                let path = pasted_path(&text);
                if !path.is_empty() {
                    *buf = path;
                }
            }
        } else if key == "backspace" {
            buf.pop();
        } else if key == "escape" {
            self.editing = None;
        } else if let Some(ch) = event.keystroke.key_char.as_deref() {
            if ch.chars().count() == 1 && !event.keystroke.modifiers.control && !event.keystroke.modifiers.platform {
                buf.push_str(ch);
            }
        }
        cx.notify();
    }

    fn pick_dir(&mut self, field: EditField, cx: &mut Context<Self>) {
        let start = match field {
            EditField::Root => self.root_dir.clone(),
            EditField::Hold => self.hold_dir.clone(),
            EditField::Kline => self.kline_dir.clone(),
        };
        // 等这次点击结束再弹系统窗口，避免窗口事件重入时借用冲突。
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(30)).await;
            let Some(path) = choose_folder(&start) else { return };
            let _ = this.update(cx, |this, cx| {
                match field {
                    EditField::Root => this.root_dir = path,
                    EditField::Hold => this.hold_dir = path,
                    EditField::Kline => this.kline_dir = path,
                }
                this.editing = Some(field);
                cx.notify();
            });
        })
        .detach();
    }
}

fn current_config(cx: &App) -> AppConfig {
    cx.try_global::<AppState>()
        .map(|s| s.config.lock().clone())
        .unwrap_or_default()
}

impl Focusable for AppWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AppWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.page;
        div()
            .id("app-root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| this.on_key(event, cx)))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x0a0e17))
            .text_color(rgb(0xe8edf5))
            .text_sm()
            .child(self.topbar(page, cx))
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .p_4()
                    .gap_3()
                    .when(!self.message.is_empty(), |d| {
                        d.child(
                            div()
                                .text_color(rgb(0xc9a84c))
                                .child(self.message.clone()),
                        )
                    })
                    .child(
                        div()
                            .id("page-scroll")
                            .flex_1()
                            .w_full()
                            .flex()
                            .flex_col()
                            .overflow_y_scroll()
                            .child(self.body(cx)),
                    ),
            )
    }
}

impl AppWindow {
    fn topbar(&self, page: PageKind, cx: &mut Context<Self>) -> Div {
        let pages = [
            PageKind::Holdings,
            PageKind::History,
            PageKind::Kline,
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
                .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
        )
    }

    fn body(&self, cx: &mut Context<Self>) -> Div {
        match self.page {
            PageKind::Holdings => self.holdings(cx),
            PageKind::History => self.history_page(cx),
            PageKind::Kline => self.kline_page(cx),
            PageKind::Backtest => self.backtest_page(cx),
            PageKind::Settings => self.settings_page(cx),
        }
    }

    fn holdings(&self, cx: &mut Context<Self>) -> Div {
        let Some(snap) = &self.snapshot else {
            return div().child("暂无 etf_hold.json，请先执行 make hold。");
        };
        let quotes = live_quotes(cx);
        let mut rows: Vec<(Position, Option<f64>, Option<f64>)> = snap
            .items
            .iter()
            .cloned()
            .map(|row| {
                let (day_pct, day_pnl) = day_move(&row, quotes.get(&row.code));
                (row, day_pct, day_pnl)
            })
            .collect();
        rows.sort_by(|a, b| cmp_pos(&a.0, &b.0, a.1, a.2, b.1, b.2, self.sort_key, self.sort_asc));
        let pnl_pct = if snap.cost_sum > 0.0 {
            snap.float_profit / snap.cost_sum * 100.0
        } else {
            0.0
        };
        let (today_pnl, today_prev) = rows.iter().fold((0.0, 0.0), |(pnl, prev), (row, _, day)| {
            let value = live_value(row, quotes.get(&row.code));
            match day {
                Some(v) => (pnl + v, prev + (value - v)),
                None => (pnl, prev),
            }
        });
        let today_pnl = rows.iter().any(|(_, _, d)| d.is_some()).then_some(today_pnl);
        let today_pct = (today_prev > 0.0).then(|| today_pnl.unwrap_or(0.0) / today_prev * 100.0);
        let mut col = div().w_full().flex().flex_col().gap_3().child(section_title(
            "账户摘要",
            &format!("更新 {}", if snap.fetched_at.is_empty() { &snap.date } else { &snap.fetched_at }),
        ));
        col = col.child(
            div()
                .flex()
                .gap_3()
                .flex_wrap()
                .child(stat_pair(
                    "总资产",
                    money(snap.total),
                    None,
                    "总市值",
                    money(snap.total_value),
                    None,
                ))
                .child(stat("成本", money(snap.cost_sum), None))
                .child(stat_pair(
                    "浮动盈亏",
                    money(snap.float_profit),
                    Some(snap.float_profit),
                    "盈亏比例",
                    pct(pnl_pct),
                    Some(pnl_pct),
                ))
                .child(stat("可用资金", money(snap.available), None))
                .child(stat_pair(
                    "今日盈亏",
                    today_pnl.map(money).unwrap_or_else(|| "—".into()),
                    today_pnl,
                    "今日涨幅",
                    today_pct.map(pct).unwrap_or_else(|| "—".into()),
                    today_pct,
                )),
        );
        col = col.child(section_title("权重分布", "仓位% = 市值 ÷ 市值合计"));
        let positions: Vec<Position> = rows.iter().map(|(row, _, _)| row.clone()).collect();
        col = col.child(weight_bars(&positions));
        col = col.child(section_title(
            "持仓明细",
            "点击代码复制 · 点击名称打开雪球 · 点击表头排序",
        ));
        col = col.child(hold_header(cx));
        for (i, (row, day_pct, day_pnl)) in rows.iter().enumerate() {
            col = col.child(hold_row(i, row, *day_pct, *day_pnl, cx));
        }
        col
    }

    fn history_page(&self, cx: &mut Context<Self>) -> Div {
        if self.history.is_empty() {
            return div().child("暂无历史快照，请先执行 make hold。");
        }
        let shown = filter_history(&self.history, self.hist_range);
        let first = shown.first().map(|p| p.date.as_str()).unwrap_or("");
        let last = shown.last().map(|p| p.date.as_str()).unwrap_or("");
        let totals: Vec<f64> = shown.iter().map(|p| p.total).collect();
        let values: Vec<f64> = shown.iter().map(|p| p.total_value).collect();
        let pnls: Vec<f64> = shown.iter().map(|p| p.float_profit).collect();
        let pcts: Vec<f64> = shown.iter().map(|p| p.pnl_pct).collect();
        let pnl_change = match (shown.first(), shown.last()) {
            (Some(a), Some(b)) => b.float_profit - a.float_profit,
            _ => 0.0,
        };
        let mut col = div().flex().flex_col().gap_3();
        col = col.child(section_title(
            "历史持仓",
            &format!("{} 个交易日 · {} → {}", shown.len(), first, last),
        ));
        col = col.child(
            div()
                .flex()
                .gap_2()
                .flex_wrap()
                .child(hist_btn("全部", self.hist_range == HistRange::All, HistRange::All, cx))
                .child(hist_btn("今年", self.hist_range == HistRange::Ytd, HistRange::Ytd, cx))
                .child(hist_btn("近一年", self.hist_range == HistRange::Year, HistRange::Year, cx))
                .child(hist_btn("近三月", self.hist_range == HistRange::Quarter, HistRange::Quarter, cx)),
        );
        col = col.child(
            div()
                .flex()
                .gap_3()
                .flex_wrap()
                .child(stat("期末总资产", money(totals.last().copied().unwrap_or(0.0)), None))
                .child(stat("期末浮盈", money(pnls.last().copied().unwrap_or(0.0)), Some(pnls.last().copied().unwrap_or(0.0))))
                .child(stat("区间浮盈变化", money(pnl_change), Some(pnl_change)))
                .child(stat("期末盈亏%", pct(pcts.last().copied().unwrap_or(0.0)), Some(pcts.last().copied().unwrap_or(0.0)))),
        );
        col = col.child(chart_block(
            "总资产 · 持仓市值",
            line_chart(vec![(totals, 0xc9a84c), (values, 0x3b8a8a)]),
        ));
        col = col.child(chart_block("浮动盈亏", line_chart(vec![(pnls, 0xf44336)])));
        col = col.child(chart_block("盈亏比例 %", line_chart(vec![(pcts, 0x3b8a8a)])));
        col = col.child(section_title("当日盈亏", "颜色越深变化越大 · 红涨绿跌"));
        col = col.child(daily_pnl(shown));
        col = col.child(section_title("分 ETF 成本与市值", "金线市值 · 青线成本"));
        col = col.child(etf_history_charts(shown));
        col
    }

    fn kline_page(&self, cx: &mut Context<Self>) -> Div {
        if self.kline.is_empty() {
            return div().child("暂无 K 线数据，请先执行 make kline。");
        }
        let mut col = div().flex().flex_col().gap_3().child(section_title(
            "历史日 K",
            "收盘价折线 · 52 周高低与今年涨幅",
        ));
        col = col.child(
            div()
                .flex()
                .gap_2()
                .child(range_btn("全部", self.k_range == KRange::All, KRange::All, cx))
                .child(range_btn("本年", self.k_range == KRange::Ytd, KRange::Ytd, cx))
                .child(range_btn("一年", self.k_range == KRange::Year, KRange::Year, cx))
                .child(range_btn("本月", self.k_range == KRange::Month, KRange::Month, cx)),
        );
        col = col.child(kline_info_table(&self.kline, self.k_selected, cx));
        let selected = self.kline.get(self.k_selected).or_else(|| self.kline.first());
        if let Some(series) = selected {
            let shown = filter_bars(&series.bars, self.k_range);
            let closes: Vec<f64> = shown.iter().map(|b| b.close).collect();
            let change = match (closes.first(), closes.last()) {
                (Some(a), Some(b)) if *a > 0.0 => (b - a) / a * 100.0,
                _ => 0.0,
            };
            let last_close = closes.last().copied().unwrap_or(0.0);
            let code = series.code.clone();
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .id("kline-open-name")
                            .text_color(rgb(0xc9a84c))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .child(format!("{} {}", series.name, series.code))
                            .on_click(cx.listener(move |_, _, _, _| {
                                let _ = open::that(quotes::xueqiu_url(&code));
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x8896ab))
                            .child(format!("收盘 {last_close:.3} · 区间 {}", pct(change))),
                    ),
            );
            if closes.len() >= 2 {
                col = col.child(line_chart_h(vec![(closes, 0xc9a84c)], 260.));
            } else {
                col = col.child(div().text_color(rgb(0x8896ab)).child("该区间没有 K 线"));
            }
            col = col.child(week_position(&series.bars));
        }
        col
    }

    fn backtest_page(&self, cx: &mut Context<Self>) -> Div {
        let mut col = div().flex().flex_col().gap_3().child(section_title(
            "组合定投回测",
            "分红记现金、不复投 · 均分每期合计 10000 · 当前持仓按市值分配起始资金和定投",
        ));
        col = col.child(
            div()
                .flex()
                .gap_2()
                .flex_wrap()
                .child(span_btn("今年", self.bt_span == BtSpan::Ytd, BtSpan::Ytd, cx))
                .child(span_btn("近一年", self.bt_span == BtSpan::Year1, BtSpan::Year1, cx))
                .child(span_btn("近三年", self.bt_span == BtSpan::Year3, BtSpan::Year3, cx))
                .child(span_btn("全部", self.bt_span == BtSpan::All, BtSpan::All, cx))
                .child(preset_btn("均分定投", self.bt_preset == BtPreset::Equal, BtPreset::Equal, cx))
                .child(preset_btn("当前持仓", self.bt_preset == BtPreset::Hold, BtPreset::Hold, cx))
                .child(preset_btn("不定投", self.bt_preset == BtPreset::NoDca, BtPreset::NoDca, cx))
                .child(freq_btn("每月", self.freq == Freq::Month, Freq::Month, cx))
                .child(freq_btn("每周", self.freq == Freq::Week, Freq::Week, cx)),
        );
        let Some(bt) = &self.backtest else {
            return col.child("暂无 K 线数据，请先执行 make kline。");
        };
        col = col.child(
            div()
                .text_xs()
                .text_color(rgb(0x8896ab))
                .child(format!("{} → {}", bt.from, bt.to)),
        );
        col = col.child(
            div()
                .flex()
                .gap_3()
                .flex_wrap()
                .child(stat("累计投入", money(bt.invested), None))
                .child(stat("期末市值", money(bt.final_value), None))
                .child(stat("持仓盈利", money(bt.pnl), Some(bt.pnl)))
                .child(stat("累计分红", money(bt.dividend), Some(bt.dividend)))
                .child(stat("总盈利", money(bt.profit), Some(bt.profit)))
                .child(stat("总收益率", pct(bt.total_return), Some(bt.total_return)))
                .child(stat("年化收益率", pct(bt.annual), Some(bt.annual)))
                .child(stat("最大回撤", pct(-bt.max_drawdown), Some(-bt.max_drawdown)))
                .child(stat("定投期数", bt.periods.to_string(), None)),
        );
        col = col.child(chart_block(
            "资金曲线",
            line_chart(vec![
                (bt.values.clone(), 0xc9a84c),
                (bt.invested_series.clone(), 0x3b8a8a),
            ]),
        ));
        col = col.child(chart_block(
            "收益率曲线",
            line_chart(vec![(bt.return_series.clone(), 0xc9a84c)]),
        ));
        col = col.child(chart_block(
            "股息分红",
            line_chart(vec![(bt.div_series.clone(), 0x4caf50)]),
        ));
        col
    }

    fn settings_page(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_color(rgb(0x8896ab)).child("点击路径后输入或 ⌘V 粘贴，也可以选择文件夹。Esc 结束。"))
            .child(field_label("etf_hold 目录（含 etf_hold.json 与 etf_hold/）"))
            .child(self.path_row(EditField::Hold, &self.hold_dir, "edit-hold", cx))
            .child(field_label("kline 目录（含 info.json 与年份子目录）"))
            .child(self.path_row(EditField::Kline, &self.kline_dir, "edit-kline", cx))
            .child(field_label("备用根目录（自动探测失败时使用）"))
            .child(self.path_row(EditField::Root, &self.root_dir, "edit-root", cx))
            .child(
                div()
                    .id("save-settings")
                    .mt_2()
                    .w(px(100.))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(0xc9a84c))
                    .text_color(rgb(0x0a0e17))
                    .cursor_pointer()
                    .child("保存")
                    .on_click(cx.listener(|this, _, _, cx| this.save_settings(cx))),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x5a6678))
                    .child(format!(
                        "配置文件 {}",
                        dirs::config_dir()
                            .unwrap_or_default()
                            .join("10ETF/config.json")
                            .display()
                    )),
            )
    }

    fn path_row(
        &self,
        field: EditField,
        value: &str,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .w_full()
            .flex()
            .gap_2()
            .items_center()
            .child(self.editor(field, value, id, cx))
            .child(
                div()
                    .id(SharedString::from(format!("pick-{id}")))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(0x1a2234))
                    .cursor_pointer()
                    .child("选择文件夹")
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_dir(field, cx))),
            )
    }

    fn editor(
        &self,
        field: EditField,
        value: &str,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.editing == Some(field);
        let shown = if active {
            format!("{value}_")
        } else {
            value.to_string()
        };
        div()
            .id(id)
            .flex_1()
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(if active { rgb(0xc9a84c) } else { rgb(0x1e2d45) })
            .bg(rgb(0x111827))
            .child(shown)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.editing = Some(field);
                cx.notify();
            }))
    }
}

fn hold_header(cx: &mut Context<AppWindow>) -> Div {
    div()
        .w_full()
        .flex()
        .py_1()
        .text_color(rgb(0x8896ab))
        .border_b_1()
        .border_color(rgb(0x1e2d45))
        .child(sort_h("代码", SortKey::Code, cx))
        .child(sort_h("名称", SortKey::Name, cx))
        .child(sort_h("持仓", SortKey::Amount, cx))
        .child(sort_h("现价", SortKey::Price, cx))
        .child(sort_h("市值¥", SortKey::Value, cx))
        .child(sort_h("成本", SortKey::Cost, cx))
        .child(sort_h("成本合计¥", SortKey::CostValue, cx))
        .child(sort_h("浮动盈亏¥", SortKey::Pnl, cx))
        .child(sort_h("浮动盈亏%", SortKey::Pct, cx))
        .child(sort_h("仓位%", SortKey::Weight, cx))
        .child(sort_h("今日涨幅", SortKey::DayPct, cx))
        .child(sort_h("今日盈利", SortKey::DayPnl, cx))
}

fn hold_row(
    i: usize,
    row: &Position,
    day_pct: Option<f64>,
    day_pnl: Option<f64>,
    cx: &mut Context<AppWindow>,
) -> Div {
    let code = row.code.clone();
    let code_copy = code.clone();
    let code_open = code.clone();
    let name = row.name.clone();
    div()
        .w_full()
        .flex()
        .py_1()
        .when(i % 2 == 1, |d| d.bg(rgb(0x111827)))
        .child(
            div()
                .id(SharedString::from(format!("copy-{code}")))
                .flex_1()
                .cursor_pointer()
                .text_color(rgb(0xc9a84c))
                .child(code.clone())
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(code_copy.clone()));
                    this.message = format!("已复制 {code_copy}").into();
                    cx.notify();
                })),
        )
        .child(
            div()
                .id(SharedString::from(format!("name-{code}")))
                .flex_1()
                .cursor_pointer()
                .child(name)
                .on_click(cx.listener(move |_, _, _, _| {
                    let _ = open::that(quotes::xueqiu_url(&code_open));
                })),
        )
        .child(cell(&format!("{:.0}", row.amount)))
        .child(cell(&format!("{:.3}", row.price)))
        .child(cell(&money(row.market_value)))
        .child(cell(&format!("{:.3}", row.cost)))
        .child(cell(&money(row.cost_value)))
        .child(signed_cell(&money(row.pnl), row.pnl))
        .child(signed_cell(&pct(row.pnl_pct), row.pnl_pct))
        .child(cell(&format!("{:.1}%", row.weight)))
        .child(match day_pct {
            Some(v) => signed_cell(&pct(v), v),
            None => cell("—"),
        })
        .child(match day_pnl {
            Some(v) => signed_cell(&money(v), v),
            None => cell("—"),
        })
}

fn sort_h(label: &str, key: SortKey, cx: &mut Context<AppWindow>) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("sort-{label}")))
        .flex_1()
        .cursor_pointer()
        .child(label.to_string())
        .on_click(cx.listener(move |this, _, _, cx| {
            if this.sort_key == key {
                this.sort_asc = !this.sort_asc;
            } else {
                this.sort_key = key;
                this.sort_asc = false;
            }
            cx.notify();
        }))
}

fn chip(label: &'static str, active: bool) -> gpui::Stateful<Div> {
    div()
        .id(label)
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .when(active, |d| d.bg(rgb(0xc9a84c)).text_color(rgb(0x0a0e17)))
        .when(!active, |d| d.bg(rgb(0x1a2234)))
        .child(label)
}

fn freq_btn(label: &'static str, active: bool, freq: Freq, cx: &mut Context<AppWindow>) -> impl IntoElement {
    chip(label, active).on_click(cx.listener(move |this, _, _, cx| {
        this.freq = freq;
        this.reload(cx);
    }))
}

fn span_btn(label: &'static str, active: bool, span: BtSpan, cx: &mut Context<AppWindow>) -> impl IntoElement {
    chip(label, active).on_click(cx.listener(move |this, _, _, cx| {
        this.bt_span = span;
        this.reload(cx);
    }))
}

fn preset_btn(label: &'static str, active: bool, preset: BtPreset, cx: &mut Context<AppWindow>) -> impl IntoElement {
    chip(label, active).on_click(cx.listener(move |this, _, _, cx| {
        this.bt_preset = preset;
        this.reload(cx);
    }))
}

fn range_btn(label: &'static str, active: bool, range: KRange, cx: &mut Context<AppWindow>) -> impl IntoElement {
    chip(label, active).on_click(cx.listener(move |this, _, _, cx| {
        this.k_range = range;
        cx.notify();
    }))
}

fn hist_btn(label: &'static str, active: bool, range: HistRange, cx: &mut Context<AppWindow>) -> impl IntoElement {
    chip(label, active).on_click(cx.listener(move |this, _, _, cx| {
        this.hist_range = range;
        cx.notify();
    }))
}

fn cmp_pos(
    a: &Position,
    b: &Position,
    a_pct: Option<f64>,
    a_pnl: Option<f64>,
    b_pct: Option<f64>,
    b_pnl: Option<f64>,
    key: SortKey,
    asc: bool,
) -> std::cmp::Ordering {
    let num = |x: f64, y: f64| x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal);
    let opt = |x: Option<f64>, y: Option<f64>| match (x, y) {
        (Some(x), Some(y)) => num(x, y),
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (None, None) => std::cmp::Ordering::Equal,
    };
    let ord = match key {
        SortKey::Code => a.code.cmp(&b.code),
        SortKey::Name => a.name.cmp(&b.name),
        SortKey::Amount => num(a.amount, b.amount),
        SortKey::Price => num(a.price, b.price),
        SortKey::Value => num(a.market_value, b.market_value),
        SortKey::Cost => num(a.cost, b.cost),
        SortKey::CostValue => num(a.cost_value, b.cost_value),
        SortKey::Pnl => num(a.pnl, b.pnl),
        SortKey::Pct => num(a.pnl_pct, b.pnl_pct),
        SortKey::Weight => num(a.weight, b.weight),
        SortKey::DayPct => opt(a_pct, b_pct),
        SortKey::DayPnl => opt(a_pnl, b_pnl),
    };
    if asc { ord } else { ord.reverse() }
}

fn section_title(title: &str, sub: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_color(rgb(0xc9a84c)).font_weight(gpui::FontWeight::SEMIBOLD).child(title.to_string()))
        .child(div().text_xs().text_color(rgb(0x8896ab)).child(sub.to_string()))
}

fn chart_block(title: &str, body: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_sm().text_color(rgb(0xe8edf5)).child(title.to_string()))
        .child(body)
}

fn weight_bars(rows: &[Position]) -> Div {
    let mut col = div().flex().flex_col().gap_1();
    let mut ordered = rows.to_vec();
    ordered.sort_by(|a, b| b.weight.partial_cmp(&a.weight).unwrap_or(std::cmp::Ordering::Equal));
    for row in ordered {
        let width = (row.weight.clamp(0.0, 100.0) as f32).max(1.0);
        col = col.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(88.)).text_xs().child(row.name.clone()))
                .child(
                    div()
                        .flex_1()
                        .h(px(8.))
                        .rounded_md()
                        .bg(rgb(0x1a2234))
                        .child(div().h_full().w(gpui::relative(width / 100.)).bg(rgb(0xc9a84c))),
                )
                .child(div().w(px(52.)).text_xs().child(format!("{:.1}%", row.weight))),
        );
    }
    col
}

fn daily_pnl(history: &[HistoryPoint]) -> Div {
    let deltas: Vec<f64> = history
        .iter()
        .enumerate()
        .map(|(i, point)| {
            let prev = if i == 0 { point.float_profit } else { history[i - 1].float_profit };
            point.float_profit - prev
        })
        .collect();
    let max = deltas.iter().fold(0.0_f64, |m, v| m.max(v.abs())).max(1.0);
    let mut row = div().flex().flex_wrap().gap_1();
    for (i, delta) in deltas.iter().enumerate() {
        let level = ((delta.abs() / max) * 4.0).ceil() as u8;
        let color = if *delta > 0.0 {
            match level {
                0 | 1 => rgb(0x5a2a28),
                2 => rgb(0x8a3a36),
                3 => rgb(0xc44a42),
                _ => rgb(0xf44336),
            }
        } else if *delta < 0.0 {
            match level {
                0 | 1 => rgb(0x1e3a32),
                2 => rgb(0x2a5a48),
                3 => rgb(0x3b8a6a),
                _ => rgb(0x4caf50),
            }
        } else {
            rgb(0x1e2d45)
        };
        let label = history.get(i).map(|p| p.date.as_str()).unwrap_or("");
        let show = label.ends_with("-01") || i == 0;
        row = row.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .child(div().w(px(12.)).h(px(12.)).rounded_sm().bg(color))
                .when(show, |d| d.child(div().text_xs().text_color(rgb(0x8896ab)).child(label.get(5..).unwrap_or(label).to_string()))),
        );
    }
    row
}

fn etf_history_charts(history: &[HistoryPoint]) -> Div {
    let mut names: Vec<(String, String)> = Vec::new();
    if let Some(last) = history.last() {
        for item in &last.items {
            if !names.iter().any(|(c, _)| c == &item.code) {
                names.push((item.code.clone(), item.name.clone()));
            }
        }
    }
    let mut col = div().flex().flex_col().gap_3();
    for (code, name) in names {
        let values: Vec<f64> = history
            .iter()
            .map(|p| p.items.iter().find(|it| it.code == code).map(|it| it.market_value).unwrap_or(0.0))
            .collect();
        let costs: Vec<f64> = history
            .iter()
            .map(|p| p.items.iter().find(|it| it.code == code).map(|it| it.cost_value).unwrap_or(0.0))
            .collect();
        let latest = values.last().copied().unwrap_or(0.0);
        col = col.child(chart_block(
            &format!("{name} {code} · {}", money(latest)),
            line_chart_h(vec![(values, 0xc9a84c), (costs, 0x3b8a8a)], 120.),
        ));
    }
    col
}

fn kline_info_table(series: &[KlineSeries], selected: usize, cx: &mut Context<AppWindow>) -> Div {
    let mut rows: Vec<(String, String, String, f64, f64)> = series
        .iter()
        .map(|s| {
            let (range, w52, ytd) = kline_stats(&s.bars);
            (s.code.clone(), s.name.clone(), range, w52, ytd)
        })
        .collect();
    rows.sort_by(|a, b| b.4.partial_cmp(&a.4).unwrap_or(std::cmp::Ordering::Equal));
    let mut col = div().w_full().flex().flex_col().gap_1().child(
        div()
            .w_full()
            .flex()
            .text_color(rgb(0x8896ab))
            .child(hcell("代码"))
            .child(hcell("名称"))
            .child(hcell("52周范围"))
            .child(hcell("52周涨幅%"))
            .child(hcell("今年涨幅%")),
    );
    for (code, name, range, w52, ytd) in rows {
        let index = series.iter().position(|s| s.code == code).unwrap_or(0);
        let active = index == selected;
        col = col.child(
            div()
                .id(SharedString::from(format!("krow-{code}")))
                .flex()
                .py_1()
                .cursor_pointer()
                .rounded_sm()
                .when(active, |d| d.bg(rgb(0x1a2234)))
                .w_full()
                .child(cell(&code))
                .child(cell(&name))
                .child(cell(&range))
                .child(signed_cell(&pct(w52), w52))
                .child(signed_cell(&pct(ytd), ytd))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.k_selected = index;
                    cx.notify();
                })),
        );
    }
    col
}

fn week_position(bars: &[KlineBar]) -> Div {
    let (range, _, _) = kline_stats(bars);
    let Some(last) = bars.last() else {
        return div();
    };
    let parts: Vec<f64> = range.split('–').filter_map(|s| s.trim().parse().ok()).collect();
    let (lo, hi) = if parts.len() == 2 { (parts[0], parts[1]) } else { (0.0, 0.0) };
    let pos = if hi > lo { ((last.close - lo) / (hi - lo)).clamp(0.0, 1.0) } else { 0.0 };
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(div().text_xs().text_color(rgb(0x8896ab)).child(format!("52周 {lo:.3}")))
        .child(
            div()
                .flex_1()
                .h(px(8.))
                .rounded_md()
                .bg(rgb(0x1a2234))
                .child(div().h_full().w(gpui::relative(pos as f32)).bg(rgb(0xc9a84c))),
        )
        .child(div().text_xs().text_color(rgb(0x8896ab)).child(format!("{hi:.3}")))
}

fn kline_stats(bars: &[KlineBar]) -> (String, f64, f64) {
    if bars.is_empty() {
        return ("—".into(), 0.0, 0.0);
    }
    let last = bars.last().unwrap();
    let year = last.date.get(..4).unwrap_or("");
    let from_52 = chrono::NaiveDate::parse_from_str(&last.date, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.checked_sub_signed(chrono::Duration::days(365)))
        .map(|d| d.format("%Y-%m-%d").to_string());
    let start_52 = from_52
        .as_ref()
        .and_then(|from| bars.iter().position(|b| b.date.as_str() >= from.as_str()))
        .unwrap_or_else(|| bars.len().saturating_sub(252));
    let window = &bars[start_52..];
    let mut low = f64::INFINITY;
    let mut high = f64::NEG_INFINITY;
    for bar in window {
        low = low.min(bar.low.min(bar.close));
        high = high.max(bar.high.max(bar.close));
    }
    let base52 = window.first().map(|b| b.close).unwrap_or(last.close);
    let w52 = if base52 > 0.0 { (last.close - base52) / base52 * 100.0 } else { 0.0 };
    let ytd_base = bars.iter().find(|b| b.date.starts_with(year)).map(|b| b.close).unwrap_or(last.close);
    let ytd = if ytd_base > 0.0 { (last.close - ytd_base) / ytd_base * 100.0 } else { 0.0 };
    (format!("{low:.3} – {high:.3}"), w52, ytd)
}

fn filter_history(history: &[HistoryPoint], range: HistRange) -> &[HistoryPoint] {
    let Some(last) = history.last() else { return history };
    let Ok(end) = chrono::NaiveDate::parse_from_str(&last.date, "%Y-%m-%d") else { return history };
    let start = match range {
        HistRange::All => return history,
        HistRange::Ytd => chrono::NaiveDate::from_ymd_opt(end.year(), 1, 1).unwrap_or(end),
        HistRange::Year => end.checked_sub_signed(chrono::Duration::days(365)).unwrap_or(end),
        HistRange::Quarter => end.checked_sub_signed(chrono::Duration::days(92)).unwrap_or(end),
    };
    let key = start.format("%Y-%m-%d").to_string();
    let idx = history.iter().position(|p| p.date.as_str() >= key.as_str()).unwrap_or(0);
    &history[idx..]
}

fn filter_bars(bars: &[KlineBar], range: KRange) -> &[KlineBar] {
    let Some(last) = bars.last() else { return bars };
    let Ok(end) = chrono::NaiveDate::parse_from_str(&last.date, "%Y-%m-%d") else { return bars };
    let start = match range {
        KRange::All => return bars,
        KRange::Ytd => chrono::NaiveDate::from_ymd_opt(end.year(), 1, 1).unwrap_or(end),
        KRange::Year => end.checked_sub_signed(chrono::Duration::days(365)).unwrap_or(end),
        KRange::Month => chrono::NaiveDate::from_ymd_opt(end.year(), end.month(), 1).unwrap_or(end),
    };
    let key = start.format("%Y-%m-%d").to_string();
    let idx = bars.iter().position(|b| b.date.as_str() >= key.as_str()).unwrap_or(0);
    &bars[idx..]
}

fn stat_value(value: String, signed: Option<f64>) -> Div {
    match signed {
        Some(v) if v > 0.0 => div().text_color(rgb(0xf44336)).child(value),
        Some(v) if v < 0.0 => div().text_color(rgb(0x4caf50)).child(value),
        _ => div().child(value),
    }
}

fn stat_item(label: &str, value: String, signed: Option<f64>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_xs().text_color(rgb(0x8896ab)).child(label.to_string()))
        .child(stat_value(value, signed))
}

fn stat(label: &str, value: String, signed: Option<f64>) -> Div {
    div()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(rgb(0x111827))
        .border_1()
        .border_color(rgb(0x1e2d45))
        .min_w(px(120.))
        .child(stat_item(label, value, signed))
}

fn stat_pair(
    a_label: &str,
    a_value: String,
    a_signed: Option<f64>,
    b_label: &str,
    b_value: String,
    b_signed: Option<f64>,
) -> Div {
    div()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(rgb(0x111827))
        .border_1()
        .border_color(rgb(0x1e2d45))
        .flex()
        .gap_4()
        .child(stat_item(a_label, a_value, a_signed))
        .child(stat_item(b_label, b_value, b_signed))
}

fn hcell(text: &str) -> Div {
    div().flex_1().child(text.to_string())
}

fn cell(text: &str) -> Div {
    div().flex_1().child(text.to_string())
}

fn signed_cell(text: &str, value: f64) -> Div {
    div()
        .flex_1()
        .when(value > 0.0, |d| d.text_color(rgb(0xf44336)))
        .when(value < 0.0, |d| d.text_color(rgb(0x4caf50)))
        .child(text.to_string())
}

fn pasted_path(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    let line = line.trim_matches(['"', '\'']);
    let line = line.strip_prefix("file://").unwrap_or(line);
    line.replace("%20", " ").trim().to_string()
}

fn choose_folder(start: &str) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let c_start = std::ffi::CString::new(start).ok()?;
        let mut buf = vec![0u8; 4096];
        let picked = unsafe {
            unsafe extern "C" {
                fn etfPickFolder(start: *const i8, out: *mut u8, out_len: usize) -> i32;
            }
            etfPickFolder(c_start.as_ptr(), buf.as_mut_ptr(), buf.len()) == 1
        };
        if !picked {
            return None;
        }
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        let text = CStr::from_bytes_until_nul(&buf[..=end]).ok()?.to_string_lossy().into_owned();
        if text.is_empty() { None } else { Some(text) }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = start;
        None
    }
}

fn field_label(text: &str) -> Div {
    div().text_color(rgb(0x8896ab)).child(text.to_string())
}

fn live_quotes(cx: &App) -> HashMap<String, quotes::QuoteRow> {
    cx.try_global::<AppState>()
        .map(|state| state.quotes().into_iter().map(|q| (q.code.clone(), q)).collect())
        .unwrap_or_default()
}

fn live_value(row: &Position, quote: Option<&quotes::QuoteRow>) -> f64 {
    quote
        .and_then(|q| q.price)
        .filter(|p| *p > 0.0)
        .map(|p| row.amount * p)
        .unwrap_or(row.market_value)
}

fn day_move(row: &Position, quote: Option<&quotes::QuoteRow>) -> (Option<f64>, Option<f64>) {
    let Some(pct) = quote.and_then(|q| q.pct) else {
        return (None, None);
    };
    let ratio = pct / 100.0;
    if (1.0 + ratio).abs() < 1e-9 {
        return (Some(pct), None);
    }
    let pnl = live_value(row, quote) * ratio / (1.0 + ratio);
    (Some(pct), Some(pnl))
}

fn money(v: f64) -> String {
    format!("{v:.2}")
}

fn pct(v: f64) -> String {
    format!("{v:+.2}%")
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

pub fn open_app_window(cx: &mut App, page: PageKind) {
    set_dock_visible(true);
    cx.activate(true);
    focus_main_window();
    if let Some(handle) = cx.try_global::<OpenWindow>().map(|w| w.0) {
        if handle
            .update(cx, |view, window, cx| {
                view.set_page(page, cx);
                window.activate_window();
            })
            .is_ok()
        {
            return;
        }
    }
    let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);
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
        move |_, cx| cx.new(|cx| AppWindow::new(page, cx)),
    ) else {
        return;
    };
    cx.set_global(OpenWindow(handle));
    let _ = handle.update(cx, |_, window, _| window.activate_window());
    set_dock_visible(true);
    focus_main_window();
}
