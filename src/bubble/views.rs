//! Alternative dashboard layouts. Each provider owns one equal-sized hit area.
use super::*;

const WHITE: Color = Color::new(247, 247, 255);
const MUTED: Color = Color::new(182, 197, 226);
const TOKEN_VALUE: Color = Color::new(141, 235, 231);
const METRIC_SURFACE: Color = Color::new(28, 41, 68);
const QUOTA_SURFACE: Color = Color::new(35, 47, 78);
const TEAL: Color = Color::new(69, 224, 200);
const VIOLET: Color = Color::new(190, 164, 255);
const LINE: Color = Color::new(54, 69, 104);
const EDGE: i32 = 13;
const BADGE: i32 = 102;
const COMPACT_BADGE: i32 = 91;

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
                (true, true) => 219,
                (true, false) => 253,
                (false, true) => 219,
                (false, false) => 294,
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
    fn cycle(&self, p: &PaintInputs) -> bool {
        self.usage(p) && p.today_text.lines().nth(1).is_some_and(|s| !s.is_empty())
    }
    fn metric_top(&self, p: &PaintInputs) -> i32 {
        if self.strip {
            34
        } else {
            70 + 29 * i32::from(self.weekly(p))
        }
    }
    fn footer_top(&self, p: &PaintInputs) -> i32 {
        self.metric_top(p) + 26 * i32::from(self.usage(p)) + 18 * i32::from(self.cycle(p))
    }
    fn height(&self, p: &PaintInputs) -> i32 {
        if p.compact {
            return 46;
        }
        if self.strip {
            return self.metric_top(p) + 25 * i32::from(self.usage(p)) + 18;
        }
        self.footer_top(p) + 18 * i32::from(self.credits(p)) + 9
    }
    fn badge_width(&self, p: &PaintInputs) -> i32 {
        if p.compact {
            COMPACT_BADGE
        } else {
            BADGE
        }
    }
    fn end(&self) -> i32 {
        self.column - EDGE
    }
    fn rect(&self, origin: (i32, i32), x: i32, y: i32, w: i32, h: i32) -> (f32, f32, f32, f32) {
        (
            (origin.0 + self.px(x)) as f32,
            (origin.1 + self.px(y)) as f32,
            self.px(w) as f32,
            self.px(h) as f32,
        )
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
    paint_widget_shell(&mut pix, w, h, m, r);
    if items.len() > 1 {
        let inset = m + l.px(10);
        let (x, y, width, height) = if l.strip {
            (w / 2, inset, 1, h - 2 * inset)
        } else {
            (inset, h / 2, w - 2 * inset, 1)
        };
        fill_rounded_rect(
            &mut pix,
            x as f32,
            y as f32,
            width as f32,
            height as f32,
            0.5,
            LINE,
        );
    }
    for (index, p) in items.iter().enumerate() {
        let origin = l.origin(index, p);
        let rect = |x, y, w, h| l.rect(origin, x, y, w, h);
        let plate = |pix: &mut Pixmap, (x, y, w, h), radius, color| {
            fill_rounded_rect(pix, x, y, w, h, l.px(radius) as f32, color);
        };
        let accent = provider_accent(p.model);
        if index != 0 {
            plate(&mut pix, rect(EDGE, 15, 6, 6), 3, accent);
        }
        plate(
            &mut pix,
            rect(l.end() - l.badge_width(p), 8, l.badge_width(p), 23),
            7,
            QUOTA_SURFACE,
        );
        if l.usage(p) {
            plate(
                &mut pix,
                rect(
                    EDGE,
                    l.metric_top(p),
                    l.column - EDGE * 2,
                    if l.strip { 23 } else { 24 },
                ),
                7,
                METRIC_SURFACE,
            );
        }
        if p.compact {
            bar(
                &mut pix,
                rect(EDGE, 35, l.column - EDGE * 2, 4),
                p.session_pct,
                accent,
            );
        } else if l.strip {
            let y = l.metric_top(p) + 25 * i32::from(l.usage(p));
            let split = l.column / 2;
            bar(
                &mut pix,
                rect(split, y + 6, l.end() - split, 3),
                p.session_pct,
                accent,
            );
        } else {
            bar(
                &mut pix,
                rect(EDGE, 55, l.column - EDGE * 2, 5),
                p.session_pct,
                accent,
            );
            if l.weekly(p) {
                bar(
                    &mut pix,
                    rect(EDGE, 83, l.column - EDGE * 2, 4),
                    p.weekly_pct,
                    accent,
                );
            }
        }
    }
    Some(pix)
}

fn bar(pix: &mut Pixmap, (x, y, w, h): (f32, f32, f32, f32), used: Option<f64>, accent: Color) {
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
            GradientStop::new(0., rgb_to_skia(accent)),
            GradientStop::new(1., rgb_to_skia(Color::from_hex("#6B89FA"))),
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

fn provider_accent(model: ProviderId) -> Color {
    if model == ProviderId::Claude {
        VIOLET
    } else {
        TEAL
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
        let end = l.end();
        let badge_start = end - l.badge_width(p);
        let pct = remaining(p.session_pct);
        let accent = provider_accent(p.model);
        let name_start = if index == 0 { 34 } else { 25 };
        label(
            name_start,
            badge_start - 5,
            19,
            14,
            WHITE,
            DT_LEFT,
            provider(p.model),
        );
        let window = if p.quota_label.is_empty() || p.quota_label == "Cota" {
            "Saldo".to_string()
        } else if p.compact {
            format!("Cota {}", p.quota_label)
        } else {
            format!("Saldo {}", p.quota_label)
        };
        let pct_start = end - if p.compact { 34 } else { 43 };
        label(
            badge_start + 7,
            pct_start - 2,
            19,
            10,
            MUTED,
            DT_LEFT,
            &window,
        );
        label(
            pct_start,
            end - 7,
            19,
            if p.compact { 15 } else { 17 },
            accent,
            DT_RIGHT,
            &pct,
        );
        if p.compact {
            continue;
        }

        let renew = l.mask & 1 != 0;
        let renewal = if !renew || p.session_text.is_empty() {
            String::new()
        } else if l.strip && p.session_pct.is_some() {
            format!("Renova {}", brief(&p.session_text))
        } else if p.session_pct.is_some() {
            format!("Renova em {}", brief(&p.session_text))
        } else {
            p.session_text.clone()
        };

        if l.strip {
            let center = l.metric_top(p) + 25 * i32::from(l.usage(p)) + 7;
            label(EDGE, l.column / 2 - 6, center, 10, MUTED, DT_LEFT, &renewal);
        } else {
            label(EDGE, end, 44, 11, MUTED, DT_LEFT, &renewal);
            if l.weekly(p) {
                let second = format!("Saldo {} · {}", p.secondary_label, remaining(p.weekly_pct));
                label(EDGE, l.column / 2 + 15, 73, 11, accent, DT_LEFT, &second);
                if renew && !p.weekly_text.is_empty() {
                    let text = format!("Renova em {}", brief(&p.weekly_text));
                    label(l.column / 2 + 18, end, 73, 11, MUTED, DT_RIGHT, &text);
                }
            }
        }

        if l.usage(p) {
            let raw_value = p.today_text.lines().next().unwrap_or_default();
            let title = daily_label(&p.today_title);
            let value = if title.starts_with("Tokens") {
                raw_value.strip_suffix(" tokens").unwrap_or(raw_value)
            } else {
                raw_value
            };
            let center = l.metric_top(p) + 12;
            let split = l.column / 2;
            label(EDGE + 8, split + 10, center, 11, MUTED, DT_LEFT, title);
            label(
                split + 13,
                end - 8,
                center,
                14,
                TOKEN_VALUE,
                DT_RIGHT,
                value,
            );
            if !l.strip && l.cycle(p) {
                if let Some(cycle) = p.today_text.lines().nth(1) {
                    label(EDGE + 8, end, center + 22, 11, MUTED, DT_LEFT, cycle);
                }
            }
        }
        if !l.strip && l.credits(p) {
            let center = l.footer_top(p) + 9;
            label(
                EDGE,
                l.column / 2 + 10,
                center,
                11,
                MUTED,
                DT_LEFT,
                p.credits_title.trim_end_matches(':'),
            );
            label(
                l.column / 2 + 13,
                end,
                center,
                10,
                MUTED,
                DT_RIGHT,
                &p.credits_text,
            );
        }
    }
}
