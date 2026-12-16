use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use eframe::egui::epaint::Hsva;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId,
    Label, Layout, Margin, Rect, RichText, Sense, Stroke, Ui, Vec2,
};

// ---------------------------------------------------------------------------
// Graphite + accent palette
// ---------------------------------------------------------------------------

pub const BG: Color32 = Color32::from_rgb(0x09, 0x0c, 0x10);
pub const SIDEBAR: Color32 = Color32::from_rgb(0x0d, 0x11, 0x16);
pub const TITLEBAR: Color32 = Color32::from_rgb(0x0b, 0x0e, 0x13);
pub const CARD: Color32 = Color32::from_rgb(0x13, 0x18, 0x1f);
pub const CARD2: Color32 = Color32::from_rgb(0x18, 0x1e, 0x27);
pub const CARD3: Color32 = Color32::from_rgb(0x11, 0x16, 0x1c);
pub const TEXT: Color32 = Color32::from_rgb(0xee, 0xf3, 0xf9);
pub const MUTED: Color32 = Color32::from_rgb(0x8b, 0x96, 0xa7);
pub const FAINT: Color32 = Color32::from_rgb(0x5c, 0x67, 0x78);
pub const BORDER: Color32 = Color32::from_rgb(0x23, 0x2b, 0x36);
pub const BORDER_SOFT: Color32 = Color32::from_rgb(0x1a, 0x21, 0x2a);
pub const TRACK: Color32 = Color32::from_rgb(0x2b, 0x35, 0x42);

pub const GREEN: Color32 = Color32::from_rgb(0x54, 0xd4, 0x7a);
pub const YELLOW: Color32 = Color32::from_rgb(0xff, 0xc3, 0x5c);
pub const RED: Color32 = Color32::from_rgb(0xff, 0x67, 0x76);
pub const AMBER: Color32 = YELLOW;

pub const CPU: Color32 = Color32::from_rgb(0x5a, 0xa9, 0xff);
pub const GPU: Color32 = Color32::from_rgb(0xc0, 0x8b, 0xff);
pub const RAM: Color32 = Color32::from_rgb(0xff, 0xb4, 0x54);
pub const VRAM: Color32 = Color32::from_rgb(0x4f, 0xe3, 0xff);

static ACCENT_VALUE: AtomicU32 = AtomicU32::new(0x80ff00);

pub fn set_accent(color: Color32) {
    ACCENT_VALUE.store(
        (color.r() as u32) << 16 | (color.g() as u32) << 8 | color.b() as u32,
        Ordering::Relaxed,
    );
}

pub fn accent() -> Color32 {
    let value = ACCENT_VALUE.load(Ordering::Relaxed);
    Color32::from_rgb(
        ((value >> 16) & 0xff) as u8,
        ((value >> 8) & 0xff) as u8,
        (value & 0xff) as u8,
    )
}

pub fn with_alpha(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// Linear blend of two colors in sRGB.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    Color32::from_rgb(
        (a.r() as f32 + (b.r() as f32 - a.r() as f32) * t).round() as u8,
        (a.g() as f32 + (b.g() as f32 - a.g() as f32) * t).round() as u8,
        (a.b() as f32 + (b.b() as f32 - a.b() as f32) * t).round() as u8,
    )
}

/// Unique color per core so lines and the legend match.
pub fn core_color(core: usize, total: usize) -> Color32 {
    let hue = core as f32 / total.max(1) as f32 * 0.86;
    Color32::from(Hsva::new(hue, 0.62, 1.0, 1.0))
}

/// Metric color by threshold: <60%/<70°C green, <85%/<85°C yellow, otherwise red.
pub fn level_color(load: Option<f32>, temp: Option<f32>, alpha: u8) -> Color32 {
    let load_hot = load.map(|v| v >= 85.0).unwrap_or(false);
    let temp_hot = temp.map(|v| v >= 85.0).unwrap_or(false);
    let load_warm = load.map(|v| v >= 60.0).unwrap_or(false);
    let temp_warm = temp.map(|v| v >= 70.0).unwrap_or(false);
    let base = if load_hot || temp_hot {
        RED
    } else if load_warm || temp_warm {
        YELLOW
    } else {
        GREEN
    };
    Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), alpha)
}

pub fn semibold_family() -> FontFamily {
    FontFamily::Name("semibold".into())
}

pub fn bold_family() -> FontFamily {
    FontFamily::Name("bold".into())
}

pub fn overlay_font() -> FontFamily {
    FontFamily::Name("overlay_mono".into())
}

pub fn numeric_family() -> FontFamily {
    FontFamily::Name("numeric".into())
}

pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let proportional = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let monospace = fonts
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();

    let mut add_font = |name: &str, path: &str| -> bool {
        let path = format!(r"C:\Windows\Fonts\{path}");
        match std::fs::read(path) {
            Ok(bytes) => {
                fonts
                    .font_data
                    .insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
                true
            }
            Err(_) => false,
        }
    };

    let has_ui = add_font("segoe_ui", "segoeui.ttf");
    let has_bold = add_font("segoe_bold", "segoeuib.ttf");
    let has_semibold = add_font("segoe_semibold", "seguisb.ttf");
    let has_semibold_italic = add_font("segoe_semibold_italic", "seguisbi.ttf");
    let has_mono = add_font("consolas", "consola.ttf");
    let has_mono_bold = add_font("consolas_bold", "consolab.ttf");

    if has_ui {
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "segoe_ui".to_owned());
    }
    if has_mono {
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "consolas".to_owned());
    }

    let mut semibold_chain = Vec::new();
    if has_semibold {
        semibold_chain.push("segoe_semibold".to_owned());
    }
    semibold_chain.extend(proportional.iter().cloned());
    fonts
        .families
        .insert(semibold_family(), semibold_chain.clone());

    let mut bold_chain = Vec::new();
    if has_bold {
        bold_chain.push("segoe_bold".to_owned());
    }
    bold_chain.extend(semibold_chain.iter().cloned());
    fonts.families.insert(bold_family(), bold_chain);

    let mut overlay_chain = Vec::new();
    if has_mono_bold {
        overlay_chain.push("consolas_bold".to_owned());
    }
    if has_mono {
        overlay_chain.push("consolas".to_owned());
    }
    overlay_chain.extend(monospace.iter().cloned());
    fonts.families.insert(overlay_font(), overlay_chain);

    let mut numeric_chain = Vec::new();
    if has_semibold_italic {
        numeric_chain.push("segoe_semibold_italic".to_owned());
    }
    if has_semibold {
        numeric_chain.push("segoe_semibold".to_owned());
    }
    numeric_chain.extend(proportional.iter().cloned());
    fonts.families.insert(numeric_family(), numeric_chain);

    ctx.set_fonts(fonts);
}

pub fn apply_style(ctx: &egui::Context, accent: Color32) {
    set_accent(accent);
    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.visuals = egui::Visuals::dark();
    style.visuals.dark_mode = true;
    style.visuals.panel_fill = BG;
    style.visuals.window_fill = CARD;
    style.visuals.extreme_bg_color = CARD3;
    style.visuals.faint_bg_color = CARD;
    style.visuals.override_text_color = Some(TEXT);
    style.visuals.selection.bg_fill = with_alpha(accent, 80);
    style.visuals.selection.stroke = Stroke::new(1.0, accent);
    style.visuals.hyperlink_color = accent;
    style.visuals.window_stroke = Stroke::new(1.0, BORDER);
    style.visuals.window_corner_radius = CornerRadius::same(12);
    style.visuals.menu_corner_radius = CornerRadius::same(9);
    style.visuals.widgets.noninteractive.bg_fill = CARD;
    style.visuals.widgets.noninteractive.weak_bg_fill = CARD;
    style.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    style.visuals.widgets.noninteractive.corner_radius = CornerRadius::same(9);
    style.visuals.widgets.inactive.bg_fill = CARD2;
    style.visuals.widgets.inactive.weak_bg_fill = CARD2;
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    style.visuals.widgets.inactive.corner_radius = CornerRadius::same(9);
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x1e, 0x26, 0x30);
    style.visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x1e, 0x26, 0x30);
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(0x30, 0x3a, 0x48));
    style.visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    style.visuals.widgets.hovered.corner_radius = CornerRadius::same(9);
    style.visuals.widgets.active.bg_fill = Color32::from_rgb(0x25, 0x2e, 0x39);
    style.visuals.widgets.active.weak_bg_fill = Color32::from_rgb(0x25, 0x2e, 0x39);
    style.visuals.widgets.active.bg_stroke = Stroke::new(1.0, with_alpha(accent, 160));
    style.visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    style.visuals.widgets.active.corner_radius = CornerRadius::same(9);
    style.visuals.widgets.open.bg_fill = CARD2;
    style.visuals.widgets.open.weak_bg_fill = CARD2;
    style.visuals.widgets.open.bg_stroke = Stroke::new(1.0, BORDER);
    style.visuals.widgets.open.fg_stroke = Stroke::new(1.0, TEXT);
    style.visuals.widgets.open.corner_radius = CornerRadius::same(9);
    style.spacing.item_spacing = Vec2::new(7.0, 7.0);
    style.spacing.button_padding = Vec2::new(10.0, 6.0);
    style.spacing.slider_width = 168.0;
    style.spacing.interact_size.y = 24.0;
    style.animation_time = 0.12;
    style.interaction.tooltip_delay = 0.4;

    style.text_styles.insert(
        egui::TextStyle::Body,
        FontId::new(12.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        FontId::new(11.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        FontId::new(9.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Monospace,
        FontId::new(10.0, FontFamily::Monospace),
    );
    style.text_styles.insert(
        egui::TextStyle::Heading,
        FontId::new(20.0, semibold_family()),
    );

    ctx.set_style_of(egui::Theme::Dark, style.clone());
    ctx.set_style_of(egui::Theme::Light, style);
}

// ---------------------------------------------------------------------------
// Icons
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub enum Icon {
    Grid,
    Target,
    Layers,
    Chart,
    Bolt,
    Cpu,
    Sliders,
    Play,
    Stop,
    Search,
    Refresh,
    Info,
    Close,
    ChevronLeft,
    Globe,
}

pub fn paint_icon(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32, width: f32) {
    let s = rect.width().min(rect.height()) / 24.0;
    let c = rect.center();
    let p = |x: f32, y: f32| egui::pos2(c.x + (x - 12.0) * s, c.y + (y - 12.0) * s);
    let stroke = Stroke::new((width * s).max(1.0), color);
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::from_min_size(p(x, y), Vec2::new(w * s, h * s));
    let line = |points: &[(f32, f32)]| {
        let points: Vec<egui::Pos2> = points.iter().map(|(x, y)| p(*x, *y)).collect();
        painter.add(egui::Shape::line(points, stroke));
    };
    match icon {
        Icon::Grid => {
            for (x, y) in [(3.0, 3.0), (14.0, 3.0), (3.0, 14.0), (14.0, 14.0)] {
                painter.rect_stroke(
                    r(x, y, 7.0, 7.0),
                    CornerRadius::same((1.5 * s) as u8),
                    stroke,
                    egui::StrokeKind::Inside,
                );
            }
        }
        Icon::Target => {
            painter.circle_stroke(p(12.0, 12.0), 7.0 * s, stroke);
            painter.circle_stroke(p(12.0, 12.0), 2.4 * s, stroke);
            line(&[(12.0, 2.0), (12.0, 5.0)]);
            line(&[(12.0, 19.0), (12.0, 22.0)]);
            line(&[(2.0, 12.0), (5.0, 12.0)]);
            line(&[(19.0, 12.0), (22.0, 12.0)]);
        }
        Icon::Layers => {
            line(&[
                (12.0, 3.0),
                (3.0, 8.0),
                (12.0, 13.0),
                (21.0, 8.0),
                (12.0, 3.0),
            ]);
            line(&[(3.0, 12.0), (12.0, 17.0), (21.0, 12.0)]);
            line(&[(3.0, 16.0), (12.0, 21.0), (21.0, 16.0)]);
        }
        Icon::Chart => {
            line(&[(4.0, 4.0), (4.0, 20.0), (20.0, 20.0)]);
            line(&[(7.0, 15.0), (11.0, 11.0), (14.0, 13.0), (19.0, 7.0)]);
        }
        Icon::Bolt => {
            line(&[
                (13.0, 2.0),
                (4.0, 14.0),
                (10.0, 14.0),
                (9.0, 22.0),
                (18.0, 10.0),
                (12.0, 10.0),
                (13.0, 2.0),
            ]);
        }
        Icon::Cpu => {
            painter.rect_stroke(
                r(7.0, 7.0, 10.0, 10.0),
                CornerRadius::same((2.0 * s) as u8),
                stroke,
                egui::StrokeKind::Inside,
            );
            for (x1, y1, x2, y2) in [
                (10.0, 2.0, 10.0, 5.0),
                (14.0, 2.0, 14.0, 5.0),
                (10.0, 19.0, 10.0, 22.0),
                (14.0, 19.0, 14.0, 22.0),
                (2.0, 10.0, 5.0, 10.0),
                (2.0, 14.0, 5.0, 14.0),
                (19.0, 10.0, 22.0, 10.0),
                (19.0, 14.0, 22.0, 14.0),
            ] {
                line(&[(x1, y1), (x2, y2)]);
            }
        }
        Icon::Sliders => {
            line(&[(4.0, 6.0), (20.0, 6.0)]);
            line(&[(4.0, 12.0), (20.0, 12.0)]);
            line(&[(4.0, 18.0), (20.0, 18.0)]);
            painter.circle_stroke(p(9.0, 6.0), 2.0 * s, stroke);
            painter.circle_stroke(p(15.0, 12.0), 2.0 * s, stroke);
            painter.circle_stroke(p(8.0, 18.0), 2.0 * s, stroke);
        }
        Icon::Play => {
            painter.add(egui::Shape::convex_polygon(
                vec![p(8.0, 5.0), p(20.0, 12.0), p(8.0, 19.0)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Stop => {
            painter.rect_filled(
                r(7.0, 7.0, 10.0, 10.0),
                CornerRadius::same((1.5 * s) as u8),
                color,
            );
        }
        Icon::Search => {
            painter.circle_stroke(p(11.0, 11.0), 6.0 * s, stroke);
            line(&[(16.0, 16.0), (21.0, 21.0)]);
        }
        Icon::Refresh => {
            painter.add(egui::Shape::line(
                (0..=18)
                    .map(|i| {
                        let a = -1.1 + i as f32 / 18.0 * 4.6;
                        p(12.0 + a.cos() * 7.0, 12.0 + a.sin() * 7.0)
                    })
                    .collect::<Vec<_>>(),
                stroke,
            ));
            line(&[(15.0, 3.2), (19.0, 5.0), (18.4, 9.2)]);
        }
        Icon::Info => {
            painter.circle_stroke(p(12.0, 12.0), 9.0 * s, stroke);
            line(&[(12.0, 11.0), (12.0, 16.0)]);
            painter.circle_filled(p(12.0, 8.0), (0.9 * s).max(0.7), color);
        }
        Icon::Close => {
            line(&[(6.0, 6.0), (18.0, 18.0)]);
            line(&[(18.0, 6.0), (6.0, 18.0)]);
        }
        Icon::ChevronLeft => {
            line(&[(15.0, 6.0), (9.0, 12.0), (15.0, 18.0)]);
        }
        Icon::Globe => {
            painter.circle_stroke(p(12.0, 12.0), 9.0 * s, stroke);
            line(&[(3.0, 12.0), (21.0, 12.0)]);
            for side in [-1.0f32, 1.0] {
                painter.add(egui::Shape::line(
                    (0..=24)
                        .map(|i| {
                            let t = i as f32 / 24.0;
                            let y = 3.0 + t * 18.0;
                            let x = 12.0 + side * (t * std::f32::consts::PI).sin() * 5.0;
                            p(x, y)
                        })
                        .collect::<Vec<_>>(),
                    stroke,
                ));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Layout and headers
// ---------------------------------------------------------------------------

pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let frame = egui::Frame::NONE
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(12, 10));
    frame
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Nested card for a component or a settings group.
pub fn subcard<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let frame = egui::Frame::NONE
        .fill(CARD3)
        .stroke(Stroke::new(1.0, BORDER_SOFT))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 8));
    frame
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

pub fn section_head(ui: &mut Ui, title: &str, right: &str) {
    ui.add_space(3.0);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(title.to_uppercase())
                .size(9.5)
                .color(MUTED)
                .family(semibold_family()),
        );
        if !right.is_empty() {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(right).size(9.0).color(FAINT));
            });
        }
    });
    ui.add_space(1.0);
}

pub fn card_head(ui: &mut Ui, title: &str, subtitle: &str) {
    ui.label(
        RichText::new(title)
            .size(11.5)
            .color(TEXT)
            .family(semibold_family()),
    );
    if !subtitle.is_empty() {
        ui.label(RichText::new(subtitle).size(9.5).color(MUTED));
    }
}

/// Larger and bolder than the regular `card_head` — used on the WiN page.
pub fn card_head_bold(ui: &mut Ui, title: &str, subtitle: &str) {
    ui.label(
        RichText::new(title)
            .size(13.0)
            .color(TEXT)
            .family(bold_family()),
    );
    if !subtitle.is_empty() {
        ui.label(RichText::new(subtitle).size(9.8).color(MUTED));
    }
}

pub fn section_title(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(2.0, 11.0), Sense::hover());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(2), accent());
        ui.add_space(2.0);
        ui.label(
            RichText::new(text.to_uppercase())
                .size(9.5)
                .color(MUTED)
                .family(semibold_family()),
        );
    });
    ui.add_space(2.0);
}

/// Compact collapsible section: the whole header row is clickable.
pub fn section(ui: &mut Ui, id: &str, title: &str, default_open: bool, add: impl FnOnce(&mut Ui)) {
    let id = ui.make_persistent_id(("fod_section", id));
    let mut open = ui
        .ctx()
        .data(|data| data.get_temp::<bool>(id))
        .unwrap_or(default_open);
    egui::Frame::NONE
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(12, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let width = ui.available_width();
            let (header, response) = ui.allocate_exact_size(Vec2::new(width, 28.0), Sense::click());
            let painter = ui.painter();
            if response.hovered() {
                painter.rect_filled(header, CornerRadius::same(7), Color32::from_white_alpha(4));
            }
            painter.text(
                header.left_center() + Vec2::new(2.0, 0.0),
                Align2::LEFT_CENTER,
                title.to_uppercase(),
                FontId::new(9.5, semibold_family()),
                if response.hovered() { TEXT } else { MUTED },
            );
            let chevron = header.right_center() + Vec2::new(-8.0, 0.0);
            let color = if response.hovered() { TEXT } else { FAINT };
            if open {
                painter.add(egui::Shape::line(
                    vec![
                        egui::pos2(chevron.x - 3.5, chevron.y - 2.0),
                        egui::pos2(chevron.x, chevron.y + 2.0),
                        egui::pos2(chevron.x + 3.5, chevron.y - 2.0),
                    ],
                    Stroke::new(1.3, color),
                ));
            } else {
                painter.add(egui::Shape::line(
                    vec![
                        egui::pos2(chevron.x - 2.0, chevron.y - 3.5),
                        egui::pos2(chevron.x + 2.0, chevron.y),
                        egui::pos2(chevron.x - 2.0, chevron.y + 3.5),
                    ],
                    Stroke::new(1.3, color),
                ));
            }
            if response.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if response.clicked() {
                open = !open;
                ui.ctx().data_mut(|data| data.insert_temp(id, open));
            }
            if open {
                ui.add_space(3.0);
                add(ui);
                ui.add_space(2.0);
            }
        });
}

pub fn info_note(ui: &mut Ui, text: &str) {
    egui::Frame::NONE
        .fill(Color32::from_rgb(0x10, 0x15, 0x1b))
        .stroke(Stroke::new(1.0, BORDER_SOFT))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(11, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                let (icon, _) = ui.allocate_exact_size(Vec2::new(14.0, 14.0), Sense::hover());
                paint_icon(ui.painter(), icon, Icon::Info, accent(), 1.6);
                ui.add_space(2.0);
                ui.add(
                    Label::new(RichText::new(text).size(9.5).color(MUTED))
                        .wrap()
                        .selectable(false),
                );
            });
        });
}

// ---------------------------------------------------------------------------
// Navigation and status
// ---------------------------------------------------------------------------

pub fn nav_item(ui: &mut Ui, icon: Icon, label: &str, active: bool) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 36.0), Sense::click());
    let painter = ui.painter();
    if active {
        painter.rect_filled(rect, CornerRadius::same(9), with_alpha(accent(), 25));
        painter.rect_filled(
            Rect::from_min_size(rect.left_top() + Vec2::new(0.0, 9.0), Vec2::new(2.0, 18.0)),
            CornerRadius::same(1),
            accent(),
        );
    } else if response.hovered() {
        painter.rect_filled(
            rect,
            CornerRadius::same(9),
            Color32::from_rgb(0x14, 0x1a, 0x21),
        );
    }
    let icon_rect = Rect::from_center_size(
        egui::pos2(rect.left() + 19.0, rect.center().y),
        Vec2::splat(16.0),
    );
    paint_icon(
        painter,
        icon_rect,
        icon,
        if active { accent() } else { MUTED },
        1.6,
    );
    painter.text(
        egui::pos2(rect.left() + 38.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::new(12.0, FontFamily::Proportional),
        if active {
            accent()
        } else if response.hovered() {
            Color32::from_rgb(0xdb, 0xe3, 0xec)
        } else {
            MUTED
        },
    );
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

pub fn status_dot(ui: &mut Ui, color: Color32, pulse: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
    let painter = ui.painter();
    let pulse_alpha = if pulse {
        let t = ui.input(|i| i.time) as f32;
        let wave = (t * 2.4).sin() * 0.5 + 0.5;
        (120.0 + wave * 135.0) as u8
    } else {
        255
    };
    painter.circle_filled(rect.center(), 3.5, with_alpha(color, 36));
    painter.circle_filled(rect.center(), 2.6, with_alpha(color, pulse_alpha));
}

pub fn segmented(ui: &mut Ui, id: &str, options: &[&str], selected: usize) -> Option<usize> {
    let widths: Vec<f32> = options
        .iter()
        .map(|label| (label.chars().count() as f32 * 5.4 + 14.0).max(30.0))
        .collect();
    let width = widths.iter().sum::<f32>() + 6.0 + options.len().saturating_sub(1) as f32 * 2.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 26.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(9),
        Color32::from_rgb(0x0f, 0x14, 0x1a),
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(9),
        Stroke::new(1.0, BORDER),
        egui::StrokeKind::Inside,
    );
    let mut clicked = None;
    let mut x = rect.left() + 3.0;
    for (index, label) in options.iter().enumerate() {
        let w = widths[index];
        let btn = Rect::from_min_size(egui::pos2(x, rect.top() + 3.0), Vec2::new(w, 20.0));
        let response = ui.interact(
            btn,
            ui.id().with(("fod_segment", id, index)),
            Sense::click(),
        );
        let active = index == selected;
        if active {
            painter.rect_filled(
                btn,
                CornerRadius::same(6),
                Color32::from_rgb(0x20, 0x28, 0x33),
            );
        } else if response.hovered() {
            painter.rect_filled(
                btn,
                CornerRadius::same(6),
                Color32::from_rgb(0x17, 0x1d, 0x25),
            );
        }
        painter.text(
            btn.center(),
            Align2::CENTER_CENTER,
            *label,
            FontId::new(8.5, semibold_family()),
            if active {
                Color32::from_rgb(0xf0, 0xf5, 0xfa)
            } else {
                MUTED
            },
        );
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if response.clicked() {
            clicked = Some(index);
        }
        x += w + 2.0;
    }
    clicked
}

pub fn system_card(
    ui: &mut Ui,
    width: f32,
    icon: Icon,
    title: &str,
    subtitle: &str,
    color: Color32,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 56.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(12), CARD);
    painter.rect_stroke(
        rect,
        CornerRadius::same(12),
        Stroke::new(1.0, BORDER),
        egui::StrokeKind::Inside,
    );
    let icon_rect = Rect::from_min_size(rect.left_top() + Vec2::new(11.0, 14.0), Vec2::splat(27.0));
    painter.rect_filled(
        icon_rect,
        CornerRadius::same(8),
        Color32::from_rgb(0x1a, 0x22, 0x2c),
    );
    painter.rect_stroke(
        icon_rect,
        CornerRadius::same(8),
        Stroke::new(1.0, Color32::from_rgb(0x28, 0x32, 0x3e)),
        egui::StrokeKind::Inside,
    );
    paint_icon(
        &painter.with_clip_rect(icon_rect),
        Rect::from_center_size(icon_rect.center(), Vec2::splat(13.0)),
        icon,
        accent(),
        1.5,
    );
    let text_clip = Rect::from_min_max(
        egui::pos2(icon_rect.right() + 9.0, rect.top() + 12.0),
        egui::pos2(rect.right() - 20.0, rect.bottom() - 8.0),
    );
    painter.with_clip_rect(text_clip).text(
        text_clip.left_top(),
        Align2::LEFT_TOP,
        title,
        FontId::new(10.0, FontFamily::Proportional),
        Color32::from_rgb(0xcf, 0xd9, 0xe4),
    );
    painter.with_clip_rect(text_clip).text(
        text_clip.left_top() + Vec2::new(0.0, 14.0),
        Align2::LEFT_TOP,
        subtitle,
        FontId::new(8.5, FontFamily::Proportional),
        FAINT,
    );
    painter.circle_filled(egui::pos2(rect.right() - 12.0, rect.center().y), 2.6, color);
}

pub fn pill(ui: &mut Ui, text: &str, color: Color32) {
    let width = (text.chars().count() as f32 * 5.6 + 18.0).max(28.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(7), with_alpha(color, 14));
    painter.rect_stroke(
        rect,
        CornerRadius::same(7),
        Stroke::new(1.0, with_alpha(color, 50)),
        egui::StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::new(9.0, semibold_family()),
        color,
    );
}

// ---------------------------------------------------------------------------
// Toggles and chips
// ---------------------------------------------------------------------------

fn paint_switch(
    painter: &egui::Painter,
    rect: Rect,
    on: bool,
    color: Color32,
    enabled: bool,
    hovered: bool,
) {
    let track = Rect::from_center_size(rect.center(), Vec2::new(rect.width().min(36.0), 17.0));
    let fill = if !enabled {
        CARD3
    } else if on {
        mix(TRACK, color, if hovered { 0.38 } else { 0.30 })
    } else if hovered {
        Color32::from_rgb(0x33, 0x3d, 0x4a)
    } else {
        TRACK
    };
    painter.rect_filled(track, CornerRadius::same(9), fill);
    if !on || !enabled {
        painter.rect_stroke(
            track,
            CornerRadius::same(9),
            Stroke::new(
                1.0,
                if enabled {
                    BORDER
                } else {
                    with_alpha(BORDER, 90)
                },
            ),
            egui::StrokeKind::Inside,
        );
    }
    let knob_x = if on {
        track.right() - 8.5
    } else {
        track.left() + 8.5
    };
    let knob_color = if !enabled {
        FAINT
    } else if on {
        color
    } else {
        Color32::from_rgb(0x89, 0x95, 0xa5)
    };
    painter.circle_filled(egui::pos2(knob_x, track.center().y), 7.0, knob_color);
    if on && enabled {
        painter.circle_stroke(
            egui::pos2(knob_x, track.center().y),
            8.5,
            Stroke::new(1.0, with_alpha(color, 28)),
        );
    }
}

pub fn toggle(ui: &mut Ui, on: &mut bool, label: &str) -> bool {
    toggle_color(ui, on, label, accent())
}

pub fn toggle_color(ui: &mut Ui, on: &mut bool, label: &str, color: Color32) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 29.0), Sense::click());
    let painter = ui.painter();
    painter.text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        label,
        FontId::new(11.5, FontFamily::Proportional),
        if *on { TEXT } else { MUTED },
    );
    let track = Rect::from_min_size(
        egui::pos2(rect.right() - 36.0, rect.center().y - 9.0),
        Vec2::new(36.0, 18.0),
    );
    paint_switch(
        painter,
        track,
        *on,
        color,
        ui.is_enabled(),
        response.hovered(),
    );
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if response.clicked() {
        *on = !*on;
        true
    } else {
        false
    }
}

/// Small unlabeled toggle for component cards.
pub fn switch_color(ui: &mut Ui, on: &mut bool, color: Color32) -> bool {
    let enabled = ui.is_enabled();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(36.0, 20.0), Sense::click());
    paint_switch(ui.painter(), rect, *on, color, enabled, response.hovered());
    if response.hovered() && enabled {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if response.clicked() && enabled {
        *on = !*on;
        true
    } else {
        false
    }
}

pub fn toggle_tile(ui: &mut Ui, label: &str, on: &mut bool, color: Color32) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 38.0), Sense::click());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(8),
        if response.hovered() {
            Color32::from_rgb(0x16, 0x1c, 0x24)
        } else {
            CARD3
        },
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(
            1.0,
            if *on {
                with_alpha(color, 34)
            } else {
                BORDER_SOFT
            },
        ),
        egui::StrokeKind::Inside,
    );
    let switch_rect = Rect::from_center_size(
        egui::pos2(rect.right() - 24.0, rect.center().y),
        Vec2::new(30.0, 17.0),
    );
    paint_switch(
        painter,
        switch_rect,
        *on,
        color,
        ui.is_enabled(),
        response.hovered(),
    );
    let text_rect = Rect::from_min_max(
        rect.left_top() + Vec2::new(9.0, 0.0),
        egui::pos2(rect.right() - 43.0, rect.bottom()),
    );
    painter.with_clip_rect(text_rect).text(
        text_rect.left_center(),
        Align2::LEFT_CENTER,
        label,
        FontId::new(9.5, semibold_family()),
        if *on {
            Color32::from_rgb(0xc3, 0xcd, 0xd9)
        } else {
            MUTED
        },
    );
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if response.clicked() {
        *on = !*on;
        true
    } else {
        false
    }
}

/// Compact chip toggle for a component sub-metric.
pub fn chip_color(ui: &mut Ui, label: &str, on: &mut bool, color: Color32) -> bool {
    let enabled = ui.is_enabled();
    let width = (label.chars().count() as f32 * 5.9 + 15.0).max(31.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 19.0), Sense::click());
    let painter = ui.painter();
    let fill = if !enabled {
        CARD3
    } else if *on {
        mix(CARD3, color, if response.hovered() { 0.18 } else { 0.13 })
    } else if response.hovered() {
        Color32::from_rgb(0x1c, 0x23, 0x2c)
    } else {
        CARD3
    };
    painter.rect_filled(rect, CornerRadius::same(5), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(5),
        Stroke::new(
            1.0,
            if !enabled {
                with_alpha(BORDER, 90)
            } else if *on {
                with_alpha(color, 70)
            } else {
                Color32::from_rgb(0x29, 0x32, 0x3e)
            },
        ),
        egui::StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::new(8.5, FontFamily::Monospace),
        if !enabled {
            FAINT
        } else if *on {
            color
        } else {
            Color32::from_rgb(0x78, 0x84, 0x95)
        },
    );
    if response.hovered() && enabled {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if response.clicked() && enabled {
        *on = !*on;
        true
    } else {
        false
    }
}

/// Chip for a sub-metric whose sensor may not exist on this GPU.
/// Missing sensors are shown as a disabled "нет данных" chip instead of a toggle.
pub fn chip_color_available(
    ui: &mut Ui,
    label: &str,
    on: &mut bool,
    color: Color32,
    available: bool,
) -> bool {
    if available {
        return chip_color(ui, label, on, color);
    }
    let text = tr!("no data", "нет данных");
    let width = (text.chars().count() as f32 * 5.4 + 12.0).max(31.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 19.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(5), CARD3);
    painter.rect_stroke(
        rect,
        CornerRadius::same(5),
        Stroke::new(1.0, with_alpha(BORDER, 70)),
        egui::StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::new(8.0, FontFamily::Monospace),
        FAINT,
    );
    let _ = response.on_hover_text(tr!("Sensor unavailable", "Датчик недоступен"));
    false
}

// ---------------------------------------------------------------------------
// Metrics and hardware
// ---------------------------------------------------------------------------

fn spark_path(values: &[f32]) -> Option<Vec<egui::Pos2>> {
    if values.len() < 2 || values.iter().all(|value| *value <= 0.0) {
        return None;
    }
    let max = values
        .iter()
        .copied()
        .fold(0.0f32, |a, b| a.max(b))
        .max(1.0);
    let step = 1.0 / (values.len() - 1) as f32;
    Some(
        values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                egui::pos2(
                    index as f32 * step,
                    (1.0 - (value / max).clamp(0.0, 1.0)) * 0.9 + 0.05,
                )
            })
            .collect(),
    )
}

pub fn metric_card(
    ui: &mut Ui,
    width: f32,
    label: &str,
    hint: &str,
    value: &str,
    unit: &str,
    color: Color32,
    spark: &[f32],
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 96.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(12), CARD);
    painter.rect_stroke(
        rect,
        CornerRadius::same(12),
        Stroke::new(1.0, BORDER),
        egui::StrokeKind::Inside,
    );
    painter.rect_filled(
        Rect::from_min_size(
            rect.left_top() + Vec2::new(10.0, 0.0),
            Vec2::new((rect.width() - 20.0).max(0.0), 1.0),
        ),
        CornerRadius::same(1),
        with_alpha(color, 90),
    );
    painter.text(
        rect.left_top() + Vec2::new(11.0, 10.0),
        Align2::LEFT_TOP,
        label.to_uppercase(),
        FontId::new(8.5, semibold_family()),
        MUTED,
    );
    if !hint.is_empty() {
        painter.text(
            rect.right_top() + Vec2::new(-11.0, 10.0),
            Align2::RIGHT_TOP,
            hint,
            FontId::new(8.0, FontFamily::Monospace),
            FAINT,
        );
    }
    let value_pos = rect.left_top() + Vec2::new(11.0, 34.0);
    let galley = painter.layout_no_wrap(
        value.to_owned(),
        FontId::new(27.0, FontFamily::Monospace),
        color,
    );
    let value_size = galley.size();
    painter.galley(value_pos, galley, color);
    if !unit.is_empty() {
        painter.text(
            value_pos + Vec2::new(value_size.x + 4.0, value_size.y - 3.0),
            Align2::LEFT_BOTTOM,
            unit,
            FontId::new(9.0, FontFamily::Proportional),
            MUTED,
        );
    }
    if let Some(points) = spark_path(spark) {
        let area = Rect::from_min_size(
            egui::pos2(rect.right() - 63.0, rect.bottom() - 31.0),
            Vec2::new(52.0, 22.0),
        );
        let mapped: Vec<egui::Pos2> = points
            .into_iter()
            .map(|p| {
                egui::pos2(
                    area.left() + p.x * area.width(),
                    area.top() + p.y * area.height(),
                )
            })
            .collect();
        painter.add(egui::Shape::line(
            mapped,
            Stroke::new(1.4, with_alpha(color, 120)),
        ));
    }
}

pub fn hw_card(
    ui: &mut Ui,
    width: f32,
    tag: &str,
    name: &str,
    value: &str,
    unit: &str,
    percent: Option<f32>,
    color: Color32,
    meta: &str,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 82.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(12), CARD);
    painter.rect_stroke(
        rect,
        CornerRadius::same(12),
        Stroke::new(1.0, BORDER),
        egui::StrokeKind::Inside,
    );
    painter.rect_filled(
        Rect::from_min_size(
            rect.left_top() + Vec2::new(0.0, 12.0),
            Vec2::new(2.0, rect.height() - 24.0),
        ),
        CornerRadius::same(1),
        with_alpha(color, 160),
    );

    let tag_width = (tag.chars().count() as f32 * 5.2 + 12.0).max(25.0);
    let tag_rect = Rect::from_min_size(
        rect.left_top() + Vec2::new(12.0, 9.0),
        Vec2::new(tag_width, 17.0),
    );
    painter.rect_filled(tag_rect, CornerRadius::same(5), with_alpha(color, 28));
    painter.rect_stroke(
        tag_rect,
        CornerRadius::same(5),
        Stroke::new(1.0, with_alpha(color, 60)),
        egui::StrokeKind::Inside,
    );
    painter.text(
        tag_rect.center(),
        Align2::CENTER_CENTER,
        tag,
        FontId::new(8.5, semibold_family()),
        color,
    );

    let name_clip = Rect::from_min_max(
        egui::pos2(tag_rect.right() + 7.0, rect.top()),
        egui::pos2(rect.right() - 66.0, rect.top() + 35.0),
    );
    painter.with_clip_rect(name_clip).text(
        egui::pos2(name_clip.left(), 18.0 + rect.top()),
        Align2::LEFT_CENTER,
        name,
        FontId::new(10.5, FontFamily::Proportional),
        Color32::from_rgb(0xd2, 0xdb, 0xe5),
    );

    let value_font = FontId::new(14.0, FontFamily::Monospace);
    let value_galley = painter.layout_no_wrap(value.to_owned(), value_font, color);
    let value_size = value_galley.size();
    let unit_galley = if unit.is_empty() {
        None
    } else {
        Some(painter.layout_no_wrap(
            unit.to_owned(),
            FontId::new(8.0, FontFamily::Proportional),
            MUTED,
        ))
    };
    let unit_width = unit_galley
        .as_ref()
        .map(|galley| galley.size().x + 3.0)
        .unwrap_or(0.0);
    let group_x = rect.right() - 12.0 - value_size.x - unit_width;
    let group_y = rect.top() + 8.0;
    painter.galley(egui::pos2(group_x, group_y), value_galley, color);
    if let Some(unit_galley) = unit_galley {
        let unit_y = group_y + value_size.y - unit_galley.size().y - 1.0;
        painter.galley(
            egui::pos2(group_x + value_size.x + 3.0, unit_y),
            unit_galley,
            MUTED,
        );
    }

    let bar = Rect::from_min_size(
        rect.left_top() + Vec2::new(12.0, 39.0),
        Vec2::new(rect.width() - 24.0, 3.0),
    );
    painter.rect_filled(
        bar,
        CornerRadius::same(2),
        Color32::from_rgb(0x21, 0x29, 0x34),
    );
    if let Some(percent) = percent {
        let load = (percent / 100.0).clamp(0.0, 1.0);
        if load > 0.0 {
            painter.rect_filled(
                Rect::from_min_size(bar.min, Vec2::new(bar.width() * load, bar.height())),
                CornerRadius::same(2),
                level_color(Some(percent), None, 255),
            );
        }
    }
    let meta_clip = Rect::from_min_max(
        rect.left_top() + Vec2::new(12.0, 45.0),
        rect.right_bottom() - Vec2::new(12.0, 6.0),
    );
    painter.with_clip_rect(meta_clip).text(
        meta_clip.left_top(),
        Align2::LEFT_TOP,
        meta,
        FontId::new(8.5, FontFamily::Monospace),
        Color32::from_rgb(0x7f, 0x8b, 0x9b),
    );
}

fn chart_points(values: &[f32], area: Rect, max: f32) -> Vec<egui::Pos2> {
    if values.len() < 2 {
        return Vec::new();
    }
    let max = max.max(1.0);
    let step = area.width() / (values.len() - 1) as f32;
    values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            egui::pos2(
                area.left() + index as f32 * step,
                area.bottom() - (value / max).clamp(0.0, 1.0) * area.height(),
            )
        })
        .collect()
}

fn paint_area_fill(painter: &egui::Painter, points: &[egui::Pos2], color: Color32) {
    if points.len() < 2 {
        return;
    }
    let bottom = painter.clip_rect().bottom();
    let mut mesh = egui::Mesh::default();
    let top = with_alpha(color, 34);
    let zero = with_alpha(color, 0);
    let n = points.len() as u32;
    for point in points {
        mesh.colored_vertex(*point, top);
    }
    for point in points {
        mesh.colored_vertex(egui::pos2(point.x, bottom), zero);
    }
    for i in 0..n.saturating_sub(1) {
        mesh.add_triangle(i, i + 1, n + i);
        mesh.add_triangle(i + 1, n + i + 1, n + i);
    }
    painter.add(mesh);
}

fn chart_grid(painter: &egui::Painter, area: Rect, max: f32, suffix: &str) {
    let rows = 4;
    for row in 0..=rows {
        let t = row as f32 / rows as f32;
        let y = area.top() + area.height() * t;
        painter.add(egui::Shape::dashed_line(
            &[egui::pos2(area.left(), y), egui::pos2(area.right(), y)],
            Stroke::new(1.0, Color32::from_rgb(0x20, 0x28, 0x33)),
            2.0,
            5.0,
        ));
        let value = max * (1.0 - t);
        painter.text(
            egui::pos2(area.left() - 6.0, y),
            Align2::RIGHT_CENTER,
            format!("{value:.0}{suffix}"),
            FontId::new(7.5, FontFamily::Monospace),
            FAINT,
        );
    }
}

pub fn mini_chart(ui: &mut Ui, title: &str, fps: &[f32], low: &[f32], right: &str, height: f32) {
    let frame = egui::Frame::NONE
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(12, 9));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(title)
                    .size(10.5)
                    .color(TEXT)
                    .family(semibold_family()),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(right).size(8.5).color(FAINT));
                ui.label(RichText::new("1% low").size(8.0).color(FAINT));
                let (sample, _) = ui.allocate_exact_size(Vec2::new(14.0, 8.0), Sense::hover());
                ui.painter().add(egui::Shape::dashed_line(
                    &[
                        egui::pos2(sample.left(), sample.center().y),
                        egui::pos2(sample.right(), sample.center().y),
                    ],
                    Stroke::new(1.2, YELLOW),
                    3.0,
                    3.0,
                ));
                ui.label(RichText::new("FPS").size(8.0).color(FAINT));
                ui.painter().circle_filled(sample.center(), 2.4, accent());
            });
        });
        ui.add_space(4.0);
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
        let painter = ui.painter().with_clip_rect(rect);
        let area = rect.shrink2(Vec2::new(4.0, 4.0));
        let max = fps
            .iter()
            .chain(low.iter())
            .copied()
            .fold(0.0f32, f32::max)
            .max(60.0)
            * 1.08;
        chart_grid(&painter, area, max, "");
        let low_points = chart_points(low, area, max);
        let fps_points = chart_points(fps, area, max);
        let has_fps = fps_points.len() > 1 && fps.iter().any(|value| *value > 0.0);
        if has_fps {
            paint_area_fill(&painter, &fps_points, accent());
            painter.add(egui::Shape::line(fps_points, Stroke::new(1.6, accent())));
        }
        if low_points.len() > 1 && low.iter().any(|value| *value > 0.0) {
            painter.add(egui::Shape::dashed_line(
                &low_points,
                Stroke::new(1.1, with_alpha(YELLOW, 210)),
                3.0,
                4.0,
            ));
        }
        if !has_fps {
            painter.text(
                area.center(),
                Align2::CENTER_CENTER,
                tr!(
                    "Data will appear after capture starts",
                    "Данные появятся после старта захвата"
                ),
                FontId::new(9.0, FontFamily::Proportional),
                FAINT,
            );
        }
    });
}

pub struct GraphSeries<'a> {
    pub values: &'a [f32],
    pub color: Color32,
    pub dashed: bool,
    pub fill: bool,
}

pub fn graph_card(
    ui: &mut Ui,
    title: &str,
    subtitle: &str,
    now: &str,
    now_unit: &str,
    now_color: Color32,
    series: &[GraphSeries<'_>],
    max: f32,
    axis_suffix: &str,
    legend: &[(Color32, &str, bool)],
    footer_right: &str,
    height: f32,
) {
    let frame = egui::Frame::NONE
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(13, 11));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(title)
                        .size(11.0)
                        .color(TEXT)
                        .family(semibold_family()),
                );
                ui.label(RichText::new(subtitle).size(8.8).color(FAINT));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let galley = ui.painter().layout_no_wrap(
                    now.to_owned(),
                    FontId::new(20.0, FontFamily::Monospace),
                    now_color,
                );
                let size = galley.size();
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                ui.painter().galley(rect.left_top(), galley, now_color);
                ui.label(RichText::new(now_unit).size(8.5).color(MUTED));
            });
        });
        ui.add_space(6.0);
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
        let painter = ui.painter().with_clip_rect(rect);
        let area = Rect::from_min_max(
            rect.left_top() + Vec2::new(30.0, 4.0),
            rect.right_bottom() - Vec2::new(2.0, 4.0),
        );
        let max = max.max(1.0);
        chart_grid(&painter, area, max, axis_suffix);
        let has_data = series
            .iter()
            .any(|line| line.values.iter().any(|value| *value > 0.0));
        for line in series {
            let points = chart_points(line.values, area, max);
            if points.len() < 2 {
                continue;
            }
            if line.fill {
                let clip = painter.clip_rect();
                let mut mesh = egui::Mesh::default();
                let top = with_alpha(line.color, 32);
                let zero = with_alpha(line.color, 0);
                let n = points.len() as u32;
                for point in &points {
                    mesh.colored_vertex(*point, top);
                }
                for point in &points {
                    mesh.colored_vertex(egui::pos2(point.x, clip.bottom()), zero);
                }
                for i in 0..n.saturating_sub(1) {
                    mesh.add_triangle(i, i + 1, n + i);
                    mesh.add_triangle(i + 1, n + i + 1, n + i);
                }
                painter.add(mesh);
            }
            if line.dashed {
                painter.add(egui::Shape::dashed_line(
                    &points,
                    Stroke::new(1.1, line.color),
                    3.0,
                    4.0,
                ));
            } else {
                painter.add(egui::Shape::line(points, Stroke::new(1.7, line.color)));
            }
        }
        if !has_data {
            painter.text(
                area.center(),
                Align2::CENTER_CENTER,
                tr!("No data — start capture", "Нет данных — запустите захват"),
                FontId::new(9.0, FontFamily::Proportional),
                FAINT,
            );
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            for (color, label, dashed) in legend {
                let (sample, _) = ui.allocate_exact_size(Vec2::new(13.0, 8.0), Sense::hover());
                if *dashed {
                    ui.painter().add(egui::Shape::dashed_line(
                        &[
                            egui::pos2(sample.left(), sample.center().y),
                            egui::pos2(sample.right(), sample.center().y),
                        ],
                        Stroke::new(1.2, *color),
                        3.0,
                        3.0,
                    ));
                } else {
                    ui.painter().line_segment(
                        [
                            egui::pos2(sample.left(), sample.center().y),
                            egui::pos2(sample.right(), sample.center().y),
                        ],
                        Stroke::new(1.6, *color),
                    );
                }
                ui.label(RichText::new(*label).size(8.5).color(MUTED));
                ui.add_space(3.0);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(footer_right).size(8.3).color(FAINT));
            });
        });
    });
}

pub fn process_row(
    ui: &mut Ui,
    letter: char,
    icon_texture: Option<&egui::TextureHandle>,
    name: &str,
    badge: &str,
    selected: bool,
) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 27.0), Sense::click());
    let painter = ui.painter();
    let bg = if selected {
        mix(CARD3, accent(), 0.10)
    } else if response.hovered() {
        Color32::from_rgb(0x17, 0x1d, 0x25)
    } else {
        Color32::TRANSPARENT
    };
    painter.rect_filled(rect, CornerRadius::same(7), bg);
    if selected {
        painter.rect_stroke(
            rect,
            CornerRadius::same(7),
            Stroke::new(1.0, with_alpha(accent(), 70)),
            egui::StrokeKind::Inside,
        );
    }
    let icon = Rect::from_center_size(
        egui::pos2(rect.left() + 15.0, rect.center().y),
        Vec2::splat(18.0),
    );
    if let Some(texture) = icon_texture {
        painter.image(
            texture.id(),
            icon.shrink(1.0),
            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        painter.rect_filled(
            icon,
            CornerRadius::same(5),
            Color32::from_rgb(0x1c, 0x24, 0x2e),
        );
        painter.text(
            icon.center(),
            Align2::CENTER_CENTER,
            letter.to_uppercase().to_string(),
            FontId::new(8.5, semibold_family()),
            if selected { accent() } else { MUTED },
        );
    }
    let badge_width = if badge.is_empty() {
        0.0
    } else {
        (badge.chars().count() as f32 * 5.0 + 10.0).max(24.0)
    };
    let name_clip = Rect::from_min_max(
        egui::pos2(icon.right() + 7.0, rect.top()),
        egui::pos2(rect.right() - badge_width - 8.0, rect.bottom()),
    );
    painter.with_clip_rect(name_clip).text(
        name_clip.left_center(),
        Align2::LEFT_CENTER,
        name,
        FontId::new(9.5, FontFamily::Monospace),
        if selected {
            Color32::from_rgb(0xe8, 0xf0, 0xf8)
        } else {
            Color32::from_rgb(0xb4, 0xc0, 0xce)
        },
    );
    if !badge.is_empty() {
        painter.text(
            egui::pos2(rect.right() - 7.0, rect.center().y),
            Align2::RIGHT_CENTER,
            badge,
            FontId::new(8.0, FontFamily::Proportional),
            if selected { accent() } else { FAINT },
        );
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

pub fn keycap(ui: &mut Ui, text: &str) {
    let width = text.chars().count() as f32 * 5.4 + 14.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 19.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(5), CARD3);
    painter.rect_stroke(
        rect,
        CornerRadius::same(5),
        Stroke::new(1.0, BORDER),
        egui::StrokeKind::Inside,
    );
    painter.rect_filled(
        Rect::from_min_size(
            rect.left_bottom() + Vec2::new(2.0, -1.5),
            Vec2::new(rect.width() - 4.0, 1.0),
        ),
        CornerRadius::same(1),
        Color32::from_rgb(0x2a, 0x33, 0x3f),
    );
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::new(8.5, FontFamily::Monospace),
        Color32::from_rgb(0xcf, 0xd9, 0xe4),
    );
}

// ---------------------------------------------------------------------------
// Settings rows, color dots, component cards
// ---------------------------------------------------------------------------

pub fn slider_row(
    ui: &mut Ui,
    label: &str,
    value: &mut i32,
    min: i32,
    max: i32,
    suffix: &str,
    color: Color32,
) -> bool {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 31.0), Sense::hover());
    let painter = ui.painter();
    painter.text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        label,
        FontId::new(10.0, FontFamily::Proportional),
        Color32::from_rgb(0xb8, 0xc3, 0xd0),
    );
    let label_w = 90.0;
    let value_w = 48.0;
    let track = Rect::from_min_max(
        egui::pos2(rect.left() + label_w, rect.center().y - 1.5),
        egui::pos2(rect.right() - value_w, rect.center().y + 1.5),
    );
    let interaction = Rect::from_min_max(
        egui::pos2(track.left() - 5.0, rect.top()),
        egui::pos2(track.right() + 5.0, rect.bottom()),
    );
    let response = ui.interact(
        interaction,
        ui.id().with(("fod_slider", label)),
        Sense::click_and_drag(),
    );
    let mut changed = false;
    if response.dragged() || response.clicked() {
        if let Some(pointer) = response.interact_pointer_pos() {
            let t = ((pointer.x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0);
            let new_value = min + ((max - min) as f32 * t).round() as i32;
            if new_value != *value {
                *value = new_value;
                changed = true;
            }
        }
    }
    let t = ((*value - min) as f32 / (max - min).max(1) as f32).clamp(0.0, 1.0);
    painter.rect_filled(track, CornerRadius::same(2), TRACK);
    painter.rect_filled(
        Rect::from_min_size(track.min, Vec2::new(track.width() * t, track.height())),
        CornerRadius::same(2),
        with_alpha(color, 220),
    );
    let knob = egui::pos2(track.left() + track.width() * t, track.center().y);
    painter.circle_filled(knob, 6.0, color);
    painter.circle_stroke(knob, 6.0, Stroke::new(2.0, BG));
    painter.text(
        rect.right_center(),
        Align2::RIGHT_CENTER,
        format!("{value}{suffix}"),
        FontId::new(9.5, FontFamily::Monospace),
        MUTED,
    );
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    changed
}

pub fn color_dot(ui: &mut Ui, color: &mut Color32, size: f32) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let painter = ui.painter();
    painter.circle_filled(rect.center(), size * 0.32, with_alpha(*color, 34));
    painter.circle_filled(rect.center(), size * 0.255, *color);
    if response.hovered() {
        painter.circle_stroke(
            rect.center(),
            size * 0.38,
            Stroke::new(1.0, Color32::from_white_alpha(80)),
        );
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let mut changed = false;
    if egui::Popup::menu(&response)
        .show(|ui| {
            ui.set_min_width(232.0);
            ui.spacing_mut().slider_width = 208.0;
            ui.label(
                RichText::new(tr!("Block color", "Цвет блока"))
                    .size(10.0)
                    .color(MUTED)
                    .family(semibold_family()),
            );
            changed = egui::color_picker::color_picker_color32(
                ui,
                color,
                egui::color_picker::Alpha::Opaque,
            );
        })
        .is_some()
    {
        // the popup is simply open; the color change is tracked above
    }
    changed
}

pub fn preset_dot(ui: &mut Ui, color: Color32, selected: bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
    let painter = ui.painter();
    let center = rect.center();
    if response.hovered() {
        painter.circle_filled(center, 10.0, with_alpha(color, 36));
    }
    painter.circle_filled(center, 6.5, color);
    if selected {
        painter.circle_stroke(
            center,
            8.5,
            Stroke::new(1.2, Color32::from_white_alpha(190)),
        );
    } else {
        painter.circle_stroke(
            center,
            8.5,
            Stroke::new(1.0, Color32::from_rgb(0x30, 0x3a, 0x48)),
        );
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

pub struct CompAction {
    pub toggled: bool,
    pub color_changed: bool,
}

/// Component card: tag, name, color, master toggle and arbitrary body.
pub fn comp_card<R>(
    ui: &mut Ui,
    tag: &str,
    name: &str,
    live: &str,
    color: &mut Color32,
    on: &mut bool,
    body: impl FnOnce(&mut Ui, Color32) -> R,
) -> (CompAction, R) {
    let mut toggled = false;
    let mut color_changed = false;
    let frame = egui::Frame::NONE
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 8));
    let shown = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        let enabled = *on;
        let text_color = if enabled {
            Color32::from_rgb(0xc9, 0xd3, 0xde)
        } else {
            FAINT
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let tag_width = (tag.chars().count() as f32 * 5.4 + 10.0).max(25.0);
            let (tag_rect, _) = ui.allocate_exact_size(Vec2::new(tag_width, 16.0), Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(tag_rect, CornerRadius::same(4), with_alpha(*color, 28));
            painter.rect_stroke(
                tag_rect,
                CornerRadius::same(4),
                Stroke::new(1.0, with_alpha(*color, 58)),
                egui::StrokeKind::Inside,
            );
            painter.text(
                tag_rect.center(),
                Align2::CENTER_CENTER,
                tag,
                FontId::new(8.0, semibold_family()),
                if enabled { *color } else { FAINT },
            );
            let name_width = (ui.available_width() - 70.0).max(26.0);
            ui.add_sized(
                Vec2::new(name_width, 16.0),
                Label::new(RichText::new(name).size(9.5).color(text_color)).truncate(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                toggled = switch_color(ui, on, *color);
                color_changed = color_dot(ui, color, 20.0);
            });
        });
        ui.add_space(5.0);
        let live_color = if enabled {
            Color32::from_rgb(0x8d, 0x99, 0xa9)
        } else {
            FAINT
        };
        ui.add(
            Label::new(
                RichText::new(live)
                    .size(8.8)
                    .color(live_color)
                    .family(FontFamily::Monospace),
            )
            .truncate(),
        );
        ui.add_space(5.0);
        let result = ui.add_enabled_ui(enabled, |ui| body(ui, *color)).inner;
        result
    });
    let rect = shown.response.rect;
    if *on {
        ui.painter().rect_filled(
            Rect::from_min_size(
                rect.left_top() + Vec2::new(0.0, 10.0),
                Vec2::new(2.0, rect.height() - 20.0),
            ),
            CornerRadius::same(1),
            with_alpha(*color, 150),
        );
    }
    (
        CompAction {
            toggled,
            color_changed,
        },
        shown.inner,
    )
}

pub fn mode_tile(ui: &mut Ui, width: f32, title: &str, subtitle: &str, active: bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 68.0), Sense::click());
    let painter = ui.painter();
    let color = accent();
    painter.rect_filled(
        rect,
        CornerRadius::same(9),
        if active {
            mix(CARD3, color, 0.07)
        } else if response.hovered() {
            Color32::from_rgb(0x15, 0x1b, 0x23)
        } else {
            CARD3
        },
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(9),
        Stroke::new(
            1.0,
            if active {
                with_alpha(color, 120)
            } else {
                BORDER
            },
        ),
        egui::StrokeKind::Inside,
    );
    painter.text(
        rect.left_top() + Vec2::new(10.0, 9.0),
        Align2::LEFT_TOP,
        title,
        FontId::new(10.5, semibold_family()),
        if active {
            TEXT
        } else {
            Color32::from_rgb(0xe2, 0xea, 0xf3)
        },
    );
    let radio_center = egui::pos2(rect.right() - 17.0, rect.top() + 17.0);
    painter.circle_stroke(
        radio_center,
        6.5,
        Stroke::new(
            1.0,
            if active {
                color
            } else {
                Color32::from_rgb(0x3a, 0x46, 0x55)
            },
        ),
    );
    if active {
        painter.circle_filled(radio_center, 3.0, color);
    }
    let text_rect = Rect::from_min_max(
        rect.left_top() + Vec2::new(10.0, 25.0),
        rect.right_bottom() - Vec2::new(10.0, 5.0),
    );
    let galley = painter.layout(
        subtitle.to_owned(),
        FontId::new(9.0, FontFamily::Proportional),
        MUTED,
        text_rect.width(),
    );
    painter.galley(text_rect.left_top(), galley, MUTED);
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

/// Compact globe button with an English / Русский menu.
pub fn language_button(
    ui: &mut Ui,
    current: crate::i18n::Language,
) -> Option<crate::i18n::Language> {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(54.0, 24.0), Sense::click());
    let painter = ui.painter();
    let hovered = response.hovered();
    painter.rect_filled(
        rect,
        CornerRadius::same(7),
        if hovered { CARD2 } else { CARD },
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(7),
        Stroke::new(
            1.0,
            if hovered {
                with_alpha(accent(), 110)
            } else {
                BORDER_SOFT
            },
        ),
        egui::StrokeKind::Inside,
    );
    paint_icon(
        &painter.with_clip_rect(rect),
        Rect::from_center_size(rect.left_center() + Vec2::new(14.0, 0.0), Vec2::splat(13.0)),
        Icon::Globe,
        if hovered { accent() } else { MUTED },
        1.5,
    );
    painter.text(
        rect.left_center() + Vec2::new(25.0, 0.0),
        Align2::LEFT_CENTER,
        current.code(),
        FontId::new(9.0, semibold_family()),
        TEXT,
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let mut selected = None;
    egui::Popup::menu(&response).show(|ui| {
        ui.set_min_width(118.0);
        if ui
            .selectable_label(current == crate::i18n::Language::English, "English")
            .clicked()
        {
            selected = Some(crate::i18n::Language::English);
            ui.close();
        }
        if ui
            .selectable_label(current == crate::i18n::Language::Russian, "Русский")
            .clicked()
        {
            selected = Some(crate::i18n::Language::Russian);
            ui.close();
        }
    });
    response.on_hover_text(tr!("Language", "Язык"));
    selected
}
