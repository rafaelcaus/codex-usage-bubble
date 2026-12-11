// Anti-aliased tray badge rendering.
//
// The widget mark sits inside a square quota border. Tiny-skia renders
// the badge before CreateIconIndirect converts it to a Win32 HICON.

use std::ffi::c_void;

use tiny_skia::{Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER,
    DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};

use crate::usage::ProviderId;

const BADGE_PX: u32 = 32;
const CODEX_CYAN: [u8; 3] = [0x49, 0xe0, 0xf5];
const CLAUDE_ORANGE: [u8; 3] = [0xff, 0xa0, 0x6f];

pub fn render_hicon(kind: ProviderId, percent: Option<f64>) -> HICON {
    let pixmap = render_pixmap(kind, percent);
    pixmap_to_hicon(&pixmap).unwrap_or_default()
}

fn render_pixmap(kind: ProviderId, percent: Option<f64>) -> Pixmap {
    let mut pixmap = Pixmap::new(BADGE_PX, BADGE_PX).expect("32×32 pixmap");
    let base = base_color(kind);
    let mut background = Paint::default();
    background.set_color_rgba8(base[0], base[1], base[2], 255);
    pixmap.fill_rect(
        Rect::from_xywh(0.0, 0.0, BADGE_PX as f32, BADGE_PX as f32).unwrap(),
        &background,
        Transform::identity(),
        None,
    );

    draw_quota_border(&mut pixmap, [0x55, 0x5b, 0x66], 1.0);
    if let Some(p) = percent {
        draw_quota_border(&mut pixmap, usage_color(kind, p), (p / 100.0) as f32);
    }

    if matches!(kind, ProviderId::Claude | ProviderId::ChatGpt) {
        let center = BADGE_PX as f32 / 2.0;
        draw_widget_mark(&mut pixmap, kind, center, center);
    }

    pixmap
}

fn draw_widget_mark(pixmap: &mut Pixmap, kind: ProviderId, cx: f32, cy: f32) {
    // The longer bar identifies the provider even when both icons are visible.
    for (color, y, active) in [
        (CODEX_CYAN, cy - 4.5, kind == ProviderId::ChatGpt),
        (CLAUDE_ORANGE, cy + 4.5, kind == ProviderId::Claude),
    ] {
        let half_width = if active { 8.5 } else { 5.4 };
        let mut paint = Paint::default();
        paint.set_color_rgba8(color[0], color[1], color[2], 255);
        paint.anti_alias = true;
        let stroke = Stroke {
            width: if active { 5.0 } else { 4.0 },
            line_cap: tiny_skia::LineCap::Round,
            ..Stroke::default()
        };
        let mut builder = PathBuilder::new();
        builder.move_to(cx - half_width, y);
        builder.line_to(cx + half_width, y);
        if let Some(path) = builder.finish() {
            pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
    }
}

fn draw_quota_border(pixmap: &mut Pixmap, color: [u8; 3], fraction: f32) {
    let fraction = fraction.clamp(0.0, 1.0);
    if !fraction.is_finite() || fraction == 0.0 {
        return;
    }

    let low = 1.0;
    let high = BADGE_PX as f32 - low;
    let mid = BADGE_PX as f32 / 2.0;
    let points = [
        (mid, low),
        (high, low),
        (high, high),
        (low, high),
        (low, low),
        (mid, low),
    ];
    let mut remaining = fraction * 4.0 * (high - low);
    let mut path = PathBuilder::new();
    path.move_to(mid, low);
    for edge in points.windows(2) {
        let [(x, y), (next_x, next_y)] = [edge[0], edge[1]];
        let length = (next_x - x).abs() + (next_y - y).abs();
        let progress = (remaining / length).min(1.0);
        path.line_to(x + (next_x - x) * progress, y + (next_y - y) * progress);
        remaining -= length;
        if remaining <= 0.0 {
            break;
        }
    }
    let mut paint = Paint::default();
    paint.set_color_rgba8(color[0], color[1], color[2], 255);
    let stroke = Stroke {
        width: 2.0,
        ..Stroke::default()
    };
    if let Some(path) = path.finish() {
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn base_color(kind: ProviderId) -> [u8; 3] {
    match kind {
        // Warm orange-ish tint reads as "Claude" without copying the
        // upstream's exact #D97757; close enough to be familiar.
        ProviderId::Claude => [0x2a, 0x1f, 0x1c],
        // Cool dark slate for ChatGPT/Codex.
        ProviderId::ChatGpt => [0x1a, 0x1f, 0x26],
        // Deep green for OpenCode Go.
        ProviderId::OpenCodeGo => [0x12, 0x2a, 0x20],
    }
}

/// Quota border color for the tray badge. The badge background is always
/// dark regardless of system theme, so we pass `is_dark = true` to keep the
/// ring readable (Codex sweep stays white instead of charcoal).
fn usage_color(kind: ProviderId, percent: f64) -> [u8; 3] {
    let c = crate::usage_color::bar_fill_color(kind, true, percent);
    [c.r, c.g, c.b]
}

// ---------- Pixmap → HICON ----------

fn pixmap_to_hicon(pixmap: &Pixmap) -> Option<HICON> {
    let width = pixmap.width() as i32;
    let height = pixmap.height() as i32;
    let pixels = pixmap.data(); // tiny-skia premultiplied RGBA bytes

    // Build a 32bpp top-down DIB section for the colour bitmap.
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB
            ..Default::default()
        },
        ..Default::default()
    };

    unsafe {
        let hdc = GetDC(HWND::default());
        let mut bits: *mut c_void = std::ptr::null_mut();
        let color_bmp = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .ok()
            .unwrap_or_default();
        ReleaseDC(HWND::default(), hdc);
        if color_bmp.is_invalid() || bits.is_null() {
            return None;
        }
        // tiny-skia produces RGBA (premultiplied); GDI's DIB is BGRA. Swap.
        let pixel_count = (width * height) as usize;
        let dst = std::slice::from_raw_parts_mut(bits as *mut u32, pixel_count);
        for i in 0..pixel_count {
            let r = pixels[i * 4];
            let g = pixels[i * 4 + 1];
            let b = pixels[i * 4 + 2];
            let a = pixels[i * 4 + 3];
            dst[i] = (a as u32) << 24 | (r as u32) << 16 | (g as u32) << 8 | (b as u32);
        }

        // Monochrome AND mask — opaque pixels marked 0, transparent 1.
        let mask_row_stride = ((width + 15) / 16) * 2; // 16-bit aligned per scanline
        let mut mask = vec![0u8; (mask_row_stride * height) as usize];
        for y in 0..height {
            for x in 0..width {
                let idx = (y * width + x) as usize;
                let alpha = pixels[idx * 4 + 3];
                if alpha == 0 {
                    let byte = (y * mask_row_stride + (x / 8)) as usize;
                    mask[byte] |= 0x80 >> (x % 8);
                }
            }
        }
        let mask_bmp: HBITMAP = CreateBitmap(width, height, 1, 1, Some(mask.as_ptr() as *const _));
        if mask_bmp.is_invalid() {
            let _ = DeleteObject(color_bmp);
            return None;
        }

        let info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let hicon = CreateIconIndirect(&info).ok();

        let _ = DeleteObject(color_bmp);
        let _ = DeleteObject(mask_bmp);
        hicon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_mark_identifies_each_provider_without_hiding_quota() {
        let codex = render_pixmap(ProviderId::ChatGpt, None);
        let claude = render_pixmap(ProviderId::Claude, None);
        let used = render_pixmap(ProviderId::ChatGpt, Some(100.0));

        for badge in [&codex, &claude, &used] {
            let cyan = badge.pixel(16, 11).unwrap();
            let orange = badge.pixel(16, 20).unwrap();
            assert_eq!([cyan.red(), cyan.green(), cyan.blue()], CODEX_CYAN);
            assert_eq!([orange.red(), orange.green(), orange.blue()], CLAUDE_ORANGE);
            for (x, y) in [(0, 0), (31, 0), (0, 31), (31, 31)] {
                assert_eq!(badge.pixel(x, y).unwrap().alpha(), 255);
            }
        }

        assert_ne!(codex.pixel(7, 11), claude.pixel(7, 11));
        assert_ne!(codex.pixel(16, 0), used.pixel(16, 0));
    }
}
