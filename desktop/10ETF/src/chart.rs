use gpui::{Bounds, IntoElement, Pixels, Styled, Window, canvas, fill, point, px, rgb};

pub fn line_chart(series: Vec<(Vec<f64>, u32)>) -> impl IntoElement {
    line_chart_h(series, 180.)
}

pub fn line_chart_h(series: Vec<(Vec<f64>, u32)>, height: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| paint_lines(bounds, &series, window),
    )
    .w_full()
    .h(px(height))
}

fn paint_lines(bounds: Bounds<Pixels>, series: &[(Vec<f64>, u32)], window: &mut Window) {
    window.paint_quad(fill(bounds, rgb(0x111827)));
    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    for (ys, _) in series {
        for y in ys {
            if y.is_finite() {
                min_v = min_v.min(*y);
                max_v = max_v.max(*y);
            }
        }
    }
    if !min_v.is_finite() {
        return;
    }
    if (max_v - min_v).abs() < 1e-9 {
        max_v = min_v + 1.0;
    }
    let pad = px(10.);
    let w = (bounds.size.width - pad * 2.).max(px(1.));
    let h = (bounds.size.height - pad * 2.).max(px(1.));
    for (ys, color) in series {
        let ys = sample(ys, 240);
        if ys.len() < 2 {
            continue;
        }
        let mut path = gpui::PathBuilder::stroke(px(1.6));
        let n = (ys.len() - 1) as f32;
        for (i, y) in ys.iter().enumerate() {
            let t = ((*y - min_v) / (max_v - min_v)) as f32;
            let x = bounds.origin.x + pad + w * (i as f32 / n);
            let py = bounds.origin.y + pad + h * (1.0 - t);
            let p = point(x, py);
            if i == 0 {
                path.move_to(p);
            } else {
                path.line_to(p);
            }
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, rgb(*color));
        }
    }
}

fn sample(src: &[f64], max_points: usize) -> Vec<f64> {
    if src.len() <= max_points || max_points < 2 {
        return src.to_vec();
    }
    let last = src.len() - 1;
    (0..max_points)
        .map(|i| src[i * last / (max_points - 1)])
        .collect()
}
