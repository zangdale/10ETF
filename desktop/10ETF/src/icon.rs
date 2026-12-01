//! 与 Go tray `icon.go` 一致的模板柱状图图标。

use gpui_tray::Icon;

pub fn tray_icon() -> gpui_tray::Result<Icon> {
    const N: u32 = 32;
    let mut rgba = vec![0_u8; (N * N * 4) as usize];
    let heights = [12_i32, 18, 26, 16];
    const BAR_W: i32 = 5;
    const GAP: i32 = 3;
    const BOTTOM: i32 = 4;
    let total = heights.len() as i32 * BAR_W + (heights.len() as i32 - 1) * GAP;
    let x0 = (N as i32 - total) / 2;
    for (i, h) in heights.iter().enumerate() {
        let x = x0 + i as i32 * (BAR_W + GAP);
        let y0 = N as i32 - BOTTOM - h;
        for y in y0..(N as i32 - BOTTOM) {
            for dx in 0..BAR_W {
                let px = (x + dx) as u32;
                let py = y as u32;
                if px < N && py < N {
                    let off = ((py * N + px) * 4) as usize;
                    rgba[off] = 0;
                    rgba[off + 1] = 0;
                    rgba[off + 2] = 0;
                    rgba[off + 3] = 255;
                }
            }
        }
    }
    let icon = Icon::from_rgba(rgba, N, N);
    // 与 systray 一致：32px 画在 16pt，并作为模板图标随菜单栏变色。
    #[cfg(target_os = "macos")]
    let icon = icon.scale_factor(2.0).template(true);
    icon.build()
}
