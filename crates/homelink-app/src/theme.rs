//! The look of the app: colours, fonts, and the few building blocks (cards,
//! buttons, chips) every screen is made of.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Rect,
    RichText, Sense, Stroke, TextStyle, Vec2,
};

pub const BG: Color32 = Color32::from_rgb(13, 16, 22);
pub const PANEL: Color32 = Color32::from_rgb(17, 21, 29);
pub const CARD: Color32 = Color32::from_rgb(23, 28, 38);
pub const RAISED: Color32 = Color32::from_rgb(33, 39, 52);
pub const RAISED_HOVER: Color32 = Color32::from_rgb(43, 50, 66);
pub const BORDER: Color32 = Color32::from_rgb(41, 48, 62);
pub const TEXT: Color32 = Color32::from_rgb(232, 236, 244);
pub const MUTED: Color32 = Color32::from_rgb(140, 150, 168);
pub const ACCENT: Color32 = Color32::from_rgb(79, 140, 255);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(112, 163, 255);
pub const GREEN: Color32 = Color32::from_rgb(54, 201, 126);
pub const AMBER: Color32 = Color32::from_rgb(240, 180, 70);
pub const RED: Color32 = Color32::from_rgb(242, 92, 92);

const RADIUS: u8 = 8;
const BOLD: &str = "bold";

fn bold_family() -> FontFamily {
    FontFamily::Name(BOLD.into())
}

/// Windows' own interface fonts, when they are there; the built-in font otherwise.
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let folder = std::env::var_os("WINDIR").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into());
    let folder = folder.join("Fonts");
    let mut load = |name: &str, file: &str| -> bool {
        match std::fs::read(folder.join(file)) {
            Ok(bytes) => {
                fonts.font_data.insert(name.to_string(), Arc::new(FontData::from_owned(bytes)));
                true
            }
            Err(_) => false,
        }
    };
    let regular = load("ui-regular", "segoeui.ttf");
    let bold = load("ui-bold", "seguisb.ttf");
    let mono = load("ui-mono", "consola.ttf");

    let fallback = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    if regular {
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "ui-regular".into());
    }
    if mono {
        fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "ui-mono".into());
    }
    // The bold family always exists, so text never fails to draw.
    let mut bold_chain = fallback;
    if regular {
        bold_chain.insert(0, "ui-regular".into());
    }
    if bold {
        bold_chain.insert(0, "ui-bold".into());
    }
    fonts.families.insert(bold_family(), bold_chain);
    fonts
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(egui::Theme::Dark);
    // A dark title bar to match, where Windows supports it.
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(egui::SystemTheme::Dark));
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, FontId::new(12.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(14.5, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(14.0, FontFamily::Proportional)),
            (TextStyle::Heading, FontId::new(22.0, bold_family())),
            (TextStyle::Monospace, FontId::new(14.0, FontFamily::Monospace)),
        ]
        .into();
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(12.0, 6.0);
        style.spacing.interact_size.y = 30.0;

        let visuals = &mut style.visuals;
        visuals.dark_mode = true;
        visuals.override_text_color = Some(TEXT);
        visuals.weak_text_color = Some(MUTED);
        visuals.panel_fill = BG;
        visuals.window_fill = CARD;
        visuals.window_stroke = Stroke::new(1.0, BORDER);
        visuals.extreme_bg_color = Color32::from_rgb(10, 12, 17);
        visuals.faint_bg_color = CARD;
        visuals.selection.bg_fill = ACCENT.gamma_multiply(0.45);
        visuals.selection.stroke = Stroke::new(1.0, ACCENT_HOVER);
        visuals.hyperlink_color = ACCENT;
        visuals.error_fg_color = RED;
        visuals.warn_fg_color = AMBER;
        visuals.window_corner_radius = CornerRadius::same(10);
        visuals.menu_corner_radius = CornerRadius::same(RADIUS);

        let radius = CornerRadius::same(RADIUS);
        let widgets = &mut visuals.widgets;
        widgets.noninteractive.bg_fill = CARD;
        widgets.noninteractive.weak_bg_fill = CARD;
        widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        widgets.noninteractive.corner_radius = radius;

        widgets.inactive.bg_fill = RAISED;
        widgets.inactive.weak_bg_fill = RAISED;
        widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER);
        widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
        widgets.inactive.corner_radius = radius;
        widgets.inactive.expansion = 0.0;

        widgets.hovered.bg_fill = RAISED_HOVER;
        widgets.hovered.weak_bg_fill = RAISED_HOVER;
        widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT.gamma_multiply(0.7));
        widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        widgets.hovered.corner_radius = radius;
        widgets.hovered.expansion = 0.0;

        widgets.active.bg_fill = ACCENT.gamma_multiply(0.5);
        widgets.active.weak_bg_fill = ACCENT.gamma_multiply(0.5);
        widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
        widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        widgets.active.corner_radius = radius;
        widgets.active.expansion = 0.0;

        widgets.open.bg_fill = RAISED_HOVER;
        widgets.open.weak_bg_fill = RAISED_HOVER;
        widgets.open.bg_stroke = Stroke::new(1.0, ACCENT.gamma_multiply(0.7));
        widgets.open.corner_radius = radius;
    });
}

pub fn bold(text: impl Into<String>) -> RichText {
    RichText::new(text).family(bold_family())
}

pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text).color(MUTED)
}

/// A small capital-letter label above a group of things.
pub fn section(ui: &mut egui::Ui, text: &str) {
    ui.label(bold(text.to_uppercase()).size(11.5).color(MUTED).extra_letter_spacing(0.8));
}

/// A rounded panel that holds one thing (a PC, a transfer).
pub fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// The one button on a card that is the main thing to do.
pub fn primary(text: &str) -> egui::Button<'static> {
    egui::Button::new(bold(text).color(Color32::WHITE))
        .fill(ACCENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(RADIUS))
}

/// A button for things that are rarely needed: no background until hovered.
pub fn quiet(text: &str) -> egui::Button<'static> {
    egui::Button::new(muted(text)).fill(Color32::TRANSPARENT).stroke(Stroke::NONE)
}

/// One choice out of a few, shown as a row of buttons.
pub fn choice(text: &str, selected: bool) -> egui::Button<'static> {
    if selected {
        egui::Button::new(bold(text).color(Color32::WHITE))
            .fill(ACCENT.gamma_multiply(0.85))
            .stroke(Stroke::new(1.0, ACCENT_HOVER))
    } else {
        egui::Button::new(muted(text))
    }
}

/// A small coloured label such as "Online".
pub fn chip(ui: &mut egui::Ui, text: &str, color: Color32) {
    let galley = ui.painter().layout_no_wrap(
        text.to_string(),
        FontId::new(12.0, bold_family()),
        color,
    );
    let size = galley.size() + Vec2::new(18.0, 8.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(255), color.gamma_multiply(0.16));
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
}

pub fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

/// A little monitor, drawn rather than loaded: the picture for "a PC".
pub fn pc_icon(ui: &mut egui::Ui, size: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(10), color.gamma_multiply(0.14));
    let screen = Rect::from_center_size(
        rect.center() - Vec2::new(0.0, size * 0.06),
        Vec2::new(size * 0.5, size * 0.34),
    );
    painter.rect_stroke(screen, CornerRadius::same(3), Stroke::new(1.8, color), egui::StrokeKind::Inside);
    let foot = screen.center_bottom() + Vec2::new(0.0, size * 0.1);
    painter.line_segment([screen.center_bottom(), foot], Stroke::new(1.8, color));
    painter.line_segment(
        [foot - Vec2::new(size * 0.12, 0.0), foot + Vec2::new(size * 0.12, 0.0)],
        Stroke::new(1.8, color),
    );
}

/// The app's mark: two linked points on an accent tile.
pub fn logo(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same((size * 0.28) as u8), ACCENT);
    let (a, b) = (
        rect.center() - Vec2::new(size * 0.19, -size * 0.12),
        rect.center() + Vec2::new(size * 0.19, -size * 0.12),
    );
    painter.line_segment([a, b], Stroke::new(size * 0.09, Color32::WHITE));
    painter.circle_filled(a, size * 0.13, Color32::WHITE);
    painter.circle_filled(b, size * 0.13, Color32::WHITE);
}
