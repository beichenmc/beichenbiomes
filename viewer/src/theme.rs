//! BeichenBiomes dark obsidian & gold-cyan glass UI theme and reusable components.

use eframe::egui::{
    self, Color32, CornerRadius, FontId, Margin, RichText, Shadow, Stroke, Visuals,
};

pub const BG_OBSIDIAN: Color32 = Color32::from_rgb(11, 13, 16);
pub const CHROME_BG: Color32 = Color32::from_rgba_premultiplied(15, 17, 22, 238);
pub const GLASS_PANEL: Color32 = Color32::from_rgba_premultiplied(15, 18, 24, 222);
pub const GLASS_CARD: Color32 = Color32::from_rgba_premultiplied(22, 26, 35, 224);
pub const GLASS_PILL: Color32 = Color32::from_rgba_premultiplied(16, 19, 26, 214);
pub const GLASS_BORDER: Color32 = Color32::from_rgba_premultiplied(28, 28, 28, 28);
pub const GLASS_BORDER_HI: Color32 = Color32::from_rgba_premultiplied(98, 76, 27, 115);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(234, 233, 228);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(156, 163, 175);
pub const TEXT_DIM: Color32 = Color32::from_rgb(112, 120, 132);

pub const GOLD: Color32 = Color32::from_rgb(217, 169, 59);
pub const GOLD_BRIGHT: Color32 = Color32::from_rgb(255, 216, 115);
pub const ON_GOLD: Color32 = Color32::from_rgb(16, 18, 22);
pub const CYAN: Color32 = Color32::from_rgb(92, 200, 220);
pub const EMERALD: Color32 = Color32::from_rgb(74, 222, 128);
pub const CRIMSON: Color32 = Color32::from_rgb(239, 68, 68);

/// Apply the sleek dark-glass BeichenBiomes design tokens globally to egui.
pub fn apply_beichen_theme(ctx: &egui::Context) {
    let mut visuals = Visuals::dark();
    visuals.panel_fill = CHROME_BG;
    visuals.window_fill = GLASS_PANEL;
    visuals.extreme_bg_color = Color32::from_rgb(18, 21, 29);
    visuals.faint_bg_color = Color32::from_rgb(24, 28, 38);
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.hyperlink_color = CYAN;
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(217, 169, 59, 62);
    visuals.selection.stroke = Stroke::new(1.0_f32, GOLD);

    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.window_stroke = Stroke::new(1.0_f32, GLASS_BORDER);
    visuals.window_shadow = Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(120),
    };

    visuals.widgets.noninteractive.bg_fill = Color32::TRANSPARENT;
    visuals.widgets.noninteractive.weak_bg_fill = Color32::from_rgb(22, 26, 35);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_MUTED);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, GLASS_BORDER);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = Color32::from_rgb(26, 30, 40);
    visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(24, 28, 37);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, GLASS_BORDER);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(36, 42, 56);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(34, 40, 52);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, GLASS_BORDER_HI);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = Color32::from_rgb(46, 52, 68);
    visuals.widgets.active.weak_bg_fill = Color32::from_rgb(42, 48, 62);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, GOLD_BRIGHT);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, GOLD);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(7.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.interact_size.y = 26.0;
    style.spacing.slider_width = 148.0;
    ctx.set_style(style);
}

/// Floating frosted-glass pill container frame (used for floating HUD bars & popovers).
pub fn glass_pill_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(GLASS_PILL)
        .stroke(Stroke::new(1.0_f32, GLASS_BORDER))
        .corner_radius(CornerRadius::same(18))
        .inner_margin(Margin::symmetric(8, 5))
        .shadow(Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(105),
        })
}

/// Floating dark-glass panel / card frame (used for Minimap, Options popover, and Drawer cards).
pub fn glass_card_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(GLASS_PANEL)
        .stroke(Stroke::new(1.0_f32, GLASS_BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(10))
        .shadow(Shadow {
            offset: [0, 8],
            blur: 22,
            spread: 0,
            color: Color32::from_black_alpha(120),
        })
}

/// Compact inner sub-card frame inside drawers.
pub fn inner_card_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(GLASS_CARD)
        .stroke(Stroke::new(1.0_f32, GLASS_BORDER))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::same(9))
}

/// Pill-shaped segmented switch item (gold fill when active, calm translucent when idle).
pub fn seg_pill(ui: &mut egui::Ui, active: bool, label: &str) -> egui::Response {
    let (fill, text_col, stroke) = if active {
        (GOLD, ON_GOLD, Stroke::new(1.0_f32, GOLD_BRIGHT))
    } else {
        (Color32::TRANSPARENT, TEXT_MUTED, Stroke::NONE)
    };
    let btn = egui::Button::new(RichText::new(label).size(12.5).strong().color(text_col))
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(14));
    ui.add(btn)
}

/// Subtle toggle chip pill (cyan-gold highlight when enabled).
pub fn chip_toggle(ui: &mut egui::Ui, active: bool, label: &str) -> egui::Response {
    let (fill, text_col, stroke) = if active {
        (
            Color32::from_rgba_unmultiplied(92, 200, 220, 38),
            CYAN,
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(92, 200, 220, 125)),
        )
    } else {
        (
            Color32::from_rgba_unmultiplied(255, 255, 255, 9),
            TEXT_MUTED,
            Stroke::new(1.0_f32, GLASS_BORDER),
        )
    };
    let btn = egui::Button::new(RichText::new(label).size(11.5).color(text_col))
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(14));
    ui.add(btn)
}

/// Primary warm-gold call-to-action button (e.g. "Find Seeds").
pub fn gold_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(13.0).strong().color(ON_GOLD))
        .fill(GOLD)
        .stroke(Stroke::new(1.0_f32, GOLD_BRIGHT))
        .corner_radius(CornerRadius::same(9));
    ui.add(btn)
}

/// Uppercase muted section label inside drawers & popovers.
pub fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.label(
        RichText::new(text.to_uppercase())
            .font(FontId::proportional(10.5))
            .strong()
            .color(TEXT_DIM),
    );
}

/// 8-way compass label from heading angle in radians (`0 = +Z South`, `π/2 = +X East`, `π = -Z North`).
pub fn compass_label(fwd_x: f32, fwd_z: f32) -> &'static str {
    // Angle clockwise from North (-Z): atan2(x, -z)
    let deg = fwd_x.atan2(-fwd_z).to_degrees().rem_euclid(360.0);
    match ((deg + 22.5) / 45.0) as usize % 8 {
        0 => "N",
        1 => "NE",
        2 => "E",
        3 => "SE",
        4 => "S",
        5 => "SW",
        6 => "W",
        _ => "NW",
    }
}
