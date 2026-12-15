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

const COMPACT_BADGE: i32 = 91;

struct Layout {
    strip: bool,
    scale: f32,
    margin: i32,
    column: i32,
    row: i32,
    paired_weekly: bool,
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
            paired_weekly: false,
            mask: VISIBLE_SECTIONS.load(Ordering::Relaxed),
            count: items.len() as i32,
        };
        l.paired_weekly = strip && items.iter().any(|p| l.weekly(p));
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
    fn step(&self) -> i32 {
        if self.strip {
            24
        } else {
            32
        }
    }
    fn quota_y(&self, p: &PaintInputs, slot: i32) -> i32 {
        let center = if self.strip { 35 } else { 41 };
        center
            + self.step() * slot
            + if self.paired_weekly && !self.weekly(p) {
                self.step() / 2
            } else {
                0
            }
    }
    fn metric_top(&self, p: &PaintInputs) -> i32 {
        (if self.strip { 54 } else { 65 })
            + self.step() * i32::from(self.paired_weekly || self.weekly(p))
    }
    fn footer_top(&self, p: &PaintInputs) -> i32 {
        self.metric_top(p) + 26 * i32::from(self.usage(p)) + 18 * i32::from(self.cycle(p))
    }
    fn height(&self, p: &PaintInputs) -> i32 {
        if p.compact {
            return 46;
        }
        if self.strip {
            return self.metric_top(p) + 25 * i32::from(self.usage(p)) + 5;
        }
        self.footer_top(p) + 18 * i32::from(self.credits(p)) + 7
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
        if p.compact {
            plate(
                &mut pix,
                rect(l.end() - COMPACT_BADGE, 8, COMPACT_BADGE, 23),
                7,
                QUOTA_SURFACE,
            );
        }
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
        for slot in 0..=i32::from(l.weekly(p)) {
            let used = if slot == 0 {
                p.session_pct
            } else {
                p.weekly_pct
            };
            let y = if p.compact {
                35
            } else {
                l.quota_y(p, slot) + if l.strip { 9 } else { 12 }
            };
            bar(
                &mut pix,
                rect(EDGE, y, l.column - EDGE * 2, if l.strip { 3 } else { 4 }),
                used,
                used.map(visual::saldo).unwrap_or(MUTED),
            );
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
            GradientStop::new(
                1.,
                rgb_to_skia(Color::new(
                    accent.r.saturating_add(28),
                    accent.g.saturating_add(20),
                    accent.b.saturating_add(24),
                )),
            ),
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

fn period(raw: &str, compact: bool) -> String {
    let stale = raw.ends_with('*');
    let title = match raw.trim_end_matches('*') {
        "7d" if !compact => "Semanal",
        "5h" if !compact => "5 horas",
        "" => "Cota",
        other => other,
    };
    format!("{title}{}", if stale { "*" } else { "" })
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
            // A truncated token count could hide entire groups of digits.
            let min_px = l.px(10);
            while px > min_px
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
        let name_start = if index == 0 { 34 } else { 25 };
        let mid = l.column / 2;
        let renew = l.mask & 1 != 0;
        let header = if p.compact {
            19
        } else if l.strip {
            15
        } else {
            17
        };
        if p.compact {
            let left = end - COMPACT_BADGE;
            label(
                name_start,
                left - 4,
                header,
                14,
                WHITE,
                DT_LEFT,
                provider(p.model),
            );
            label(
                left + 6,
                end - 43,
                header,
                11,
                MUTED,
                DT_LEFT,
                &period(&p.quota_label, true),
            );
            label(
                end - 43,
                end - 5,
                header,
                15,
                p.session_pct.map(visual::saldo).unwrap_or(MUTED),
                DT_RIGHT,
                &p.session_pct.map(visual::pct).unwrap_or_else(|| "—".into()),
            );
            continue;
        }
        let value_x = if renew { mid + 5 } else { end - 48 };
        label(
            name_start,
            value_x - 32,
            header,
            13,
            WHITE,
            DT_LEFT,
            provider(p.model),
        );
        label(
            value_x - 32,
            value_x + 32,
            header,
            10,
            MUTED,
            DT_CENTER,
            "Restante",
        );
        if renew && p.session_pct.is_some() {
            label(value_x + 35, end, header, 10, MUTED, DT_RIGHT, "Renova em");
        }
        for slot in 0..=i32::from(l.weekly(p)) {
            let (used, window, time) = if slot == 0 {
                (p.session_pct, &p.quota_label, &p.session_text)
            } else {
                (p.weekly_pct, &p.secondary_label, &p.weekly_text)
            };
            let center = l.quota_y(p, slot);
            let Some(used) = used else {
                label(
                    EDGE,
                    end,
                    center,
                    11,
                    MUTED,
                    DT_LEFT,
                    if time.is_empty() {
                        "Cota indisponível"
                    } else {
                        time
                    },
                );
                continue;
            };
            let pct = visual::pct(used);
            let color = visual::saldo(used);
            let exhausted = used >= 100.;
            label(
                EDGE,
                value_x - 51,
                center,
                12,
                if exhausted { color } else { WHITE },
                DT_LEFT,
                &period(window, false),
            );
            let amount = if exhausted {
                format!("{pct} · Esgotado")
            } else {
                pct
            };
            label(
                value_x - 50,
                value_x + 50,
                center,
                if exhausted { 11 } else { 14 },
                color,
                DT_CENTER,
                &amount,
            );
            if renew {
                let t = visual::brief(time);
                label(
                    value_x + 51,
                    end,
                    center,
                    11,
                    MUTED,
                    DT_RIGHT,
                    if t.is_empty() { "—" } else { &t },
                );
            }
        }

        if l.usage(p) {
            let (title, value) = daily_metric(&p.today_title, &p.today_text);
            let center = l.metric_top(p) + 12;
            let split = EDGE + 8 + 78;
            label(EDGE + 8, split, center, 11, MUTED, DT_LEFT, title);
            label(split + 4, end - 8, center, 14, TOKEN_VALUE, DT_RIGHT, value);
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn single_weekly_and_dual_have_aligned_tokens_in_strip() {
        let mut a = PaintInputs::waiting(ProviderId::ChatGpt, false);
        a.session_pct = Some(100.);
        a.quota_label = "7d".into();
        let mut b = PaintInputs::waiting(ProviderId::Claude, false);
        b.session_pct = Some(49.);
        b.weekly_pct = Some(27.);
        let data = [a, b];
        for dpi in [96, 120, 144, 192] {
            for view in [1, 2] {
                let mut l = Layout::new(view, 130, dpi, &data);
                l.mask = 7;
                l.paired_weekly = l.strip;
                assert!(l.quota_y(&data[1], 1) + 16 <= l.metric_top(&data[1]));
                assert!(l.quota_y(&data[0], 0) + 16 <= l.metric_top(&data[0]));
                if view == 2 {
                    assert_eq!(l.metric_top(&data[0]), l.metric_top(&data[1]));
                }
                l.mask = 5;
                assert!(!l.weekly(&data[1]));
            }
        }
        assert_eq!(period("7d*", false), "Semanal*");
        assert_eq!(period("5h", false), "5 horas");
    }
}
