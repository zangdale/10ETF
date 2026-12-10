//! 按配置规则评估行情，并发送系统通知。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use notify_rust::Notification;

use crate::config::{NotifyMetric, NotifyRule, NotifySettings};
use crate::quotes::QuoteRow;

#[derive(Default)]
pub struct AlertTracker {
    last_fired: HashMap<String, Instant>,
    last_matched: HashMap<String, bool>,
}

struct FireEvent {
    rule: NotifyRule,
    name: String,
    code: String,
    actual: f64,
}

impl AlertTracker {
    pub fn evaluate(&mut self, settings: &NotifySettings, quotes: &[QuoteRow]) {
        for event in self.pending_fires(settings, quotes) {
            send_notification(&event);
        }
    }

    fn pending_fires(&mut self, settings: &NotifySettings, quotes: &[QuoteRow]) -> Vec<FireEvent> {
        if !settings.enabled {
            self.last_matched.clear();
            return Vec::new();
        }
        let by_code: HashMap<&str, &QuoteRow> =
            quotes.iter().map(|q| (q.code.as_str(), q)).collect();
        let active_ids: HashMap<&str, ()> = settings
            .rules
            .iter()
            .filter(|r| r.enabled)
            .map(|r| (r.id.as_str(), ()))
            .collect();
        self.last_matched
            .retain(|id, _| active_ids.contains_key(id.as_str()));
        self.last_fired
            .retain(|id, _| active_ids.contains_key(id.as_str()));

        let now = Instant::now();
        let mut fires = Vec::new();
        for rule in &settings.rules {
            if !rule.enabled {
                continue;
            }
            let Some(quote) = by_code.get(rule.code.as_str()) else {
                continue;
            };
            let Some(actual) = metric_value(quote, rule.metric) else {
                continue;
            };
            let matched = rule.op.matches(actual, rule.value);
            let was_matched = self.last_matched.get(&rule.id).copied().unwrap_or(false);
            self.last_matched.insert(rule.id.clone(), matched);
            if !matched {
                continue;
            }
            // 时段外不发送；仍更新匹配状态，避免开市瞬间对已满足条件重复刷屏
            if !settings.in_active_window() {
                continue;
            }
            if !should_fire(rule, was_matched, self.last_fired.get(&rule.id), now) {
                continue;
            }
            self.last_fired.insert(rule.id.clone(), now);
            fires.push(FireEvent {
                rule: rule.clone(),
                name: quote.name.clone(),
                code: quote.code.clone(),
                actual,
            });
        }
        fires
    }
}

fn metric_value(quote: &QuoteRow, metric: NotifyMetric) -> Option<f64> {
    match metric {
        NotifyMetric::Price => quote.price.filter(|v| *v > 0.0),
        NotifyMetric::K => quote.kdj_k,
    }
}

fn should_fire(
    rule: &NotifyRule,
    was_matched: bool,
    last_fired: Option<&Instant>,
    now: Instant,
) -> bool {
    if rule.cooldown_secs == 0 {
        return !was_matched;
    }
    match last_fired {
        None => true,
        Some(prev) => now.duration_since(*prev) >= Duration::from_secs(rule.cooldown_secs),
    }
}

fn send_notification(event: &FireEvent) {
    let title = format!("10ETF · {} {}", event.name, event.code);
    let body = format!(
        "{} {} {}（当前 {:.3}）",
        event.rule.metric.label(),
        event.rule.op.label(),
        format_threshold(event.rule.metric, event.rule.value),
        event.actual
    );
    if let Err(err) = Notification::new()
        .summary(&title)
        .body(&body)
        .appname("10ETF")
        .show()
    {
        eprintln!("发送通知失败: {err}");
    }
}

fn format_threshold(metric: NotifyMetric, value: f64) -> String {
    match metric {
        NotifyMetric::Price => format!("{value:.3}"),
        NotifyMetric::K => {
            if (value - value.round()).abs() < 1e-9 {
                format!("{:.0}", value.round())
            } else {
                format!("{value:.2}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::NotifyOp;

    fn quote(code: &str, price: f64, k: f64) -> QuoteRow {
        QuoteRow {
            code: code.into(),
            name: "测试".into(),
            price: Some(price),
            kdj_k: Some(k),
            ..Default::default()
        }
    }

    fn rule(id: &str, metric: NotifyMetric, op: NotifyOp, value: f64, cooldown: u64) -> NotifyRule {
        NotifyRule {
            id: id.into(),
            code: "561580".into(),
            enabled: true,
            metric,
            op,
            value,
            cooldown_secs: cooldown,
        }
    }

    fn open_settings(rules: Vec<NotifyRule>) -> NotifySettings {
        NotifySettings {
            enabled: true,
            active_start: String::new(),
            active_end: String::new(),
            rules,
        }
    }

    #[test]
    fn rising_edge_when_cooldown_zero() {
        let mut tracker = AlertTracker::default();
        let settings = open_settings(vec![rule("a", NotifyMetric::K, NotifyOp::Lt, 20.0, 0)]);
        let first = tracker.pending_fires(&settings, &[quote("561580", 1.0, 15.0)]);
        assert_eq!(first.len(), 1);
        assert_eq!(tracker.last_matched.get("a"), Some(&true));

        let again = tracker.pending_fires(&settings, &[quote("561580", 1.0, 15.0)]);
        assert!(again.is_empty());

        let cleared = tracker.pending_fires(&settings, &[quote("561580", 1.0, 25.0)]);
        assert!(cleared.is_empty());
        assert_eq!(tracker.last_matched.get("a"), Some(&false));

        let second = tracker.pending_fires(&settings, &[quote("561580", 1.0, 10.0)]);
        assert_eq!(second.len(), 1);
    }

    #[test]
    fn disabled_master_switch_skips() {
        let mut tracker = AlertTracker::default();
        let settings = NotifySettings {
            enabled: false,
            ..open_settings(vec![rule("a", NotifyMetric::Price, NotifyOp::Gt, 1.0, 0)])
        };
        let fires = tracker.pending_fires(&settings, &[quote("561580", 2.0, 50.0)]);
        assert!(fires.is_empty());
        assert!(tracker.last_fired.is_empty());
    }

    #[test]
    fn price_and_k_operators() {
        let mut tracker = AlertTracker::default();
        let settings = open_settings(vec![
            rule("p", NotifyMetric::Price, NotifyOp::Gte, 1.2, 0),
            rule("k", NotifyMetric::K, NotifyOp::Lte, 80.0, 0),
        ]);
        let fires = tracker.pending_fires(&settings, &[quote("561580", 1.25, 79.0)]);
        assert_eq!(fires.len(), 2);
    }

    #[test]
    fn outside_active_window_skips_fire_but_tracks_match() {
        let mut tracker = AlertTracker::default();
        let mut settings = open_settings(vec![rule("a", NotifyMetric::K, NotifyOp::Lt, 20.0, 0)]);
        // 使用一个几乎不可能覆盖「当前时刻」的窄时段，确保此刻在窗外
        let now = chrono::Local::now().time();
        let outside = now
            .overflowing_add_signed(chrono::Duration::hours(2))
            .0;
        settings.active_start = outside.format("%H:%M").to_string();
        settings.active_end = outside
            .overflowing_add_signed(chrono::Duration::minutes(1))
            .0
            .format("%H:%M")
            .to_string();
        assert!(!settings.in_active_window());

        let fires = tracker.pending_fires(&settings, &[quote("561580", 1.0, 15.0)]);
        assert!(fires.is_empty());
        assert_eq!(tracker.last_matched.get("a"), Some(&true));
        assert!(tracker.last_fired.is_empty());
    }
}
