//! Alternative dashboard layouts. Each provider owns one equal-sized hit area.
use super::*;

const WHITE: Color = Color::new(247, 247, 255);
const MUTED: Color = Color::new(190, 191, 217);
const TEAL: Color = Color::new(69, 224, 200);
const VIOLET: Color = Color::new(190, 164, 255);
const LINE: Color = Color::new(59, 59, 88);

struct Layout {
    strip: bool,
    scale: f32,
    margin: i32,
    column: i32,
    row: i32,
    mask: u8,
    count: i32,
}

impl Layout {
    fn new(view: u8, width: i32, dpi: u32, items: &[PaintInputs]) -> Self {
        let strip = view == 2;
        let short = items.iter().all(|p| p.compact);
        let mut l = Self {
            strip,
            scale: (1.0 + (width - MIN_BUBBLE_SIZE).max(0) as f32 / 600.0) * dpi as f32 / 96.0,
            margin: scale_to_dpi(SHADOW_MARGIN_LOGICAL, dpi),
            column: match (strip, short) {
                (true, true) => 201,
                (true, false) => 252,
                (false, true) => 220,
                (false, false) => 276,
            },
            row: 0,
            mask: VISIBLE_SECTIONS.load(Ordering::Relaxed),
            count: items.len() as i32,
        };
        l.row = items.iter().map(|p| l.height(p)).max().unwrap_or(0);
        l
    }

    fn px(&self, n: i32) -> i32 {
        (n as f32 * self.scale).round() as i32
    }
    fn size(&self) -> (i32, i32) {
        let w = self.px(self.column) * if self.strip { self.count } else { 1 };
        let h = self.px(self.row) * if self.strip { 1 } else { self.count };
        (w + 2 * self.margin, h + 2 * self.margin)
    }
    fn origin(&self, index: usize, p: &PaintInputs) -> (i32, i32) {
        let x = if self.strip {
            index as i32 * self.px(self.column)
        } else {
            0
        };
        let y = if self.strip {
            0
        } else {
            index as i32 * self.px(self.row)
        };
        (
            self.margin + x,
            self.margin + y + (self.px(self.row) - self.px(self.height(p))) / 2,
        )
    }
    fn weekly(&self, p: &PaintInputs) -> bool {
        !p.compact && self.mask & 2 != 0 && p.weekly_pct.is_some()
    }
    fn usage(&self, p: &PaintInputs) -> bool {
        !p.compact && self.mask & 4 != 0 && ProviderId::LIVE_USAGE.contains(&p.model)
    }
    fn credits(&self, p: &PaintInputs) -> bool {
        !p.compact
            && self.mask & 16 != 0
            && p.model == ProviderId::ChatGpt
            && !p.credits_title.is_empty()
    }
    fn height(&self, p: &PaintInputs) -> i32 {
        if self.strip {
            return if self.usage(p) { 54 } else { 34 };
        }
        if p.compact {
            return 48;
        }
        let cycle = self.usage(p) && p.today_text.lines().nth(1).is_some_and(|s| !s.is_empty());
        72 + 35 * i32::from(self.weekly(p))
            + 20 * (i32::from(self.usage(p)) + i32::from(cycle) + i32::from(self.credits(p)))
    }
}

pub(super) fn size(view: u8, width: i32, dpi: u32, items: &[PaintInputs]) -> (i32, i32) {
    Layout::new(view, width, dpi, items).size()
}

pub(super) fn background(view: u8, width: i32, dpi: u32, items: &[PaintInputs]) -> Option<Pixmap> {
    let l = Layout::new(view, width, dpi, items);
    let (w, h) = l.size();
    let mut pix = Pixmap::new(w as u32, h as u32)?;
    let m = l.margin;
    let r = l.px(if l.strip { 12 } else { 16 });
    paint_drop_shadow(&mut pix, w, h, m, r);
    fill_rounded_rect(
        &mut pix,
        m as f32,
        m as f32,
        (w - 2 * m) as f32,
        (h - 2 * m) as f32,
        r as f32,
        Color::from_hex("#1B1B30"),
    );
    if items.len() > 1 {
        let inset = m + l.px(9);
        let (x, y, a, b) = if l.strip {
            (w / 2, inset, 1, h - 2 * inset)
        } else {
            (inset, h / 2, w - 2 * inset, 1)
        };
        fill_rounded_rect(&mut pix, x as f32, y as f32, a as f32, b as f32, 0.5, LINE);
    }
    for (index, p) in items.iter().enumerate() {
        let (x, y) = l.origin(index, p);
        let rect = |left: i32, top: i32, width: i32, height: i32| {
            (
                (x + l.px(left)) as f32,
                (y + l.px(top)) as f32,
                l.px(width) as f32,
                l.px(height) as f32,
            )
        };
        let (a, b, c, d) = rect(12, if l.strip { 13 } else { 15 }, 7, 7);
        let accent = if p.model == ProviderId::Claude {
            VIOLET
        } else {
            TEAL
        };
        if index != 0 {
            fill_rounded_rect(&mut pix, a, b, c, d, c / 2., accent);
        }
        if !l.strip {
            bar(
                &mut pix,
                rect(13, if p.compact { 33 } else { 55 }, l.column - 26, 6),
                p.session_pct,
            );
            if l.weekly(p) {
                bar(&mut pix, rect(13, 90, l.column - 26, 5), p.weekly_pct);
            }
        }
    }
    Some(pix)
}

fn bar(pix: &mut Pixmap, (x, y, w, h): (f32, f32, f32, f32), used: Option<f64>) {
    fill_rounded_rect(pix, x, y, w, h, h / 2., LINE);
    let Some(used) = used else { return };
    let filled = w * (1.0 - used as f32 / 100.0).clamp(0., 1.);
    if filled <= 0. {
        return;
    }
    let mut paint = Paint::default();
    let Some(shader) = LinearGradient::new(
        Point::from_xy(x, y),
        Point::from_xy(x + filled, y),
        vec![
            GradientStop::new(0., rgb_to_skia(TEAL)),
            GradientStop::new(1., rgb_to_skia(Color::from_hex("#986CFF"))),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) else {
        return;
    };
    paint.shader = shader;
    paint.anti_alias = true;
    let mut path = PathBuilder::new();
    let radius = h.min(filled) / 2.;
    path.move_to(x + radius, y + h / 2.);
    path.line_to(x + filled - radius, y + h / 2.);
    if filled <= h {
        path.push_circle(x + radius, y + h / 2., radius);
        if let Some(path) = path.finish() {
            pix.fill_path(
                &path,
                &paint,
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
    } else if let Some(path) = path.finish() {
        let stroke = Stroke {
            width: h,
            line_cap: LineCap::Round,
            ..Default::default()
        };
        pix.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn provider(model: ProviderId) -> &'static str {
    match model {
        ProviderId::ChatGpt if crate::external_usage::is_external(model) => "CODEX · API",
        ProviderId::Claude if crate::external_usage::is_external(model) => "CLAUDE · API",
        ProviderId::ChatGpt => "CODEX",
        ProviderId::Claude => "CLAUDE",
        ProviderId::OpenCodeGo => "OPENCODE",
    }
}

fn remaining(used: Option<f64>) -> String {
    used.map(|n| format!("{:.0}%", (100. - n).clamp(0., 100.)))
        .unwrap_or_else(|| "—".into())
}

// Use the same countdown snapshot as the rings, including the preview.
fn brief(time: &str) -> String {
    time.replace(" e ", " ")
        .replace(" dias", "d")
        .replace(" dia", "d")
        .replace(" horas", "h")
        .replace(" hora", "h")
        .replace(" minutos", "min")
        .replace(" minuto", "min")
        .replace(" segundos", "s")
        .replace(" segundo", "s")
}

pub(super) fn text(dc: HDC, view: u8, width: i32, dpi: u32, items: &[PaintInputs]) {
    let l = Layout::new(view, width, dpi, items);
    let face = wide_str("Segoe UI");
    unsafe {
        SetBkMode(dc, TRANSPARENT);
    }
    for (index, p) in items.iter().enumerate() {
        let (x, y) = l.origin(index, p);
        let label = |left: i32,
                     right: i32,
                     center: i32,
                     font: i32,
                     color: Color,
                     align: DRAW_TEXT_FORMAT,
                     s: &str| {
            if s.is_empty() {
                return;
            }
            let rect = RECT {
                left: x + l.px(left),
                right: x + l.px(right),
                top: y + l.px(center - font),
                bottom: y + l.px(center + font),
            };
            let weight = if font >= 14 { FW_BOLD } else { FW_SEMIBOLD };
            let mut px = l.px(font);
            while px > l.px(10)
                && measure_text_w(dc, s, px, weight.0 as i32) > rect.right - rect.left - 1
            {
                px -= 1;
            }
            unsafe {
                let f = create_font(px, &face, weight.0 as i32);
                let old = SelectObject(dc, f);
                SetTextColor(dc, COLORREF(color.into_colorref()));
                draw_tail_text_in_rect(dc, &rect, s, align | DT_NOPREFIX);
                SelectObject(dc, old);
                let _ = DeleteObject(f);
            }
        };
        let end = l.column - 13;
        let pct = remaining(p.session_pct);
        let today = p.today_text.lines().next().unwrap_or_default();
        let title = p.today_title.trim_end_matches(':');
        let renew = l.mask & 1 != 0;
        if l.strip {
            let time =
                if !p.compact && renew && p.session_pct.is_some() && !p.session_text.is_empty() {
                    format!("{} · {}", p.quota_label, brief(&p.session_text))
                } else {
                    p.quota_label.clone()
                };
            label(if index == 0 { 30 } else { 25 }, 110, 16, 12, WHITE, DT_LEFT, provider(p.model));
            label(103, end - 47, 16, 11, MUTED, DT_CENTER, &time);
            label(end - 45, end, 16, 16, TEAL, DT_RIGHT, &pct);
            if l.usage(p) {
                label(12, 124, 37, 11, MUTED, DT_LEFT, title);
                label(127, end, 37, 12, WHITE, DT_RIGHT, today);
            }
            continue;
        }
        label(if index == 0 { 30 } else { 25 }, end - 101, 18, 14, WHITE, DT_LEFT, provider(p.model));
        label(
            end - 97,
            end - 54,
            18,
            11,
            MUTED,
            DT_RIGHT,
            if p.compact { &p.quota_label } else { "RESTA" },
        );
        label(end - 51, end, 18, 19, WHITE, DT_RIGHT, &pct);
        if p.compact {
            continue;
        }
        let quota = |center: i32, name: &str, time: &str, valid: bool| {
            label(13, 70, 43 + center, 12, MUTED, DT_LEFT, name);
            if renew && !time.is_empty() {
                let value = if valid {
                    format!("Renova em {}", brief(time))
                } else {
                    time.to_owned()
                };
                label(71, end, 43 + center, 12, MUTED, DT_RIGHT, &value);
            }
        };
        quota(0, &p.quota_label, &p.session_text, p.session_pct.is_some());
        let mut line = 76;
        if l.weekly(p) {
            let name = format!("{} · {}", p.secondary_label, remaining(p.weekly_pct));
            quota(35, &name, &p.weekly_text, true);
            line += 35;
        }
        if l.usage(p) {
            label(13, 136, line, 12, MUTED, DT_LEFT, title);
            label(139, end, line, 13, WHITE, DT_RIGHT, today);
            line += 20;
            if let Some(cycle) = p.today_text.lines().nth(1).filter(|s| !s.is_empty()) {
                label(13, end, line, 12, VIOLET, DT_LEFT, cycle);
                line += 20;
            }
        }
        if l.credits(p) {
            label(
                13,
                142,
                line,
                11,
                MUTED,
                DT_LEFT,
                p.credits_title.trim_end_matches(':'),
            );
            label(145, end, line, 11, MUTED, DT_RIGHT, &p.credits_text);
        }
    }
}
