use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle,
    Theme, Visuals, style::WidgetVisuals, vec2,
};

/// The app's colors, one set for light mode and one for dark mode.
pub struct Palette {
    /// Torrent list background.
    pub win: Color32,
    /// Toolbar and status bar background, row hover.
    pub pane: Color32,
    /// Details panel background.
    pub inset: Color32,
    /// Text field background.
    pub field: Color32,
    pub line: Color32,
    /// Rule between torrent rows, fainter than `line`.
    pub hairline: Color32,
    pub text: Color32,
    pub muted: Color32,
    /// Selected row.
    pub sel: Color32,
    pub accent: Color32,
    /// Text and icons on an `accent` fill.
    pub on_accent: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub err: Color32,
    /// Empty part of a progress bar.
    pub track: Color32,
}

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

impl Palette {
    pub const LIGHT: Palette = Palette {
        win: hex(0xffffff),
        pane: hex(0xf4f5f7),
        inset: hex(0xf9fafb),
        field: hex(0xffffff),
        line: hex(0xe2e4e9),
        hairline: hex(0xeff0f3),
        text: hex(0x1b1d22),
        muted: hex(0x6f7480),
        sel: hex(0xe5ecfd),
        accent: hex(0x3a6ff0),
        on_accent: Color32::WHITE,
        ok: hex(0x1f9d6a),
        warn: hex(0xc88a10),
        err: hex(0xd64538),
        track: hex(0xe3e5ea),
    };

    pub const DARK: Palette = Palette {
        win: hex(0x191a1e),
        pane: hex(0x202126),
        inset: hex(0x1c1d21),
        field: hex(0x17181c),
        line: hex(0x32343a),
        hairline: hex(0x232428),
        text: hex(0xf0f1f5),
        muted: hex(0xa1a5b0),
        sel: hex(0x26334e),
        accent: hex(0x8baaff),
        on_accent: hex(0x101933),
        ok: hex(0x63cda9),
        warn: hex(0xe0a63c),
        err: hex(0xf06a5d),
        track: hex(0x393c45),
    };
}

pub fn palette(visuals: &Visuals) -> &'static Palette {
    if visuals.dark_mode { &Palette::DARK } else { &Palette::LIGHT }
}

/// Inter SemiBold, for dialog titles (through [`TextStyle::Heading`]).
pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// Phosphor only. It cannot sit in the proportional fallback chain: Inter maps private-use
/// codepoints of its own onto half of the glyphs used here, and would win.
pub fn icons() -> FontFamily {
    FontFamily::Name("icons".into())
}

/// Sets fonts and the light and dark styles. egui picks between the two from the OS setting.
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    for (theme, palette) in [(Theme::Light, &Palette::LIGHT), (Theme::Dark, &Palette::DARK)] {
        ctx.set_visuals_of(theme, visuals(theme, palette));
        ctx.style_mut_of(theme, |style| {
            style.text_styles = [
                (TextStyle::Small, FontId::proportional(11.0)),
                (TextStyle::Body, FontId::proportional(13.0)),
                (TextStyle::Button, FontId::proportional(13.0)),
                (TextStyle::Heading, FontId::new(15.0, semibold())),
                (TextStyle::Monospace, FontId::monospace(12.0)),
            ]
            .into();
            let s = &mut style.spacing;
            s.item_spacing = vec2(8.0, 6.0);
            s.button_padding = vec2(9.0, 4.0);
            s.interact_size.y = 26.0;
            s.window_margin = Margin::same(16);
            s.menu_margin = Margin::same(5);
            s.icon_spacing = 6.0;
        });
    }
}

/// `Modal` defaults to the popup frame, whose margin is sized for menus and tooltips.
pub fn dialog(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::window(&ctx.global_style())
}

fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    for (name, bytes) in [
        ("Inter", &include_bytes!("../../assets/fonts/Inter-Regular.ttf")[..]),
        ("Inter-SemiBold", include_bytes!("../../assets/fonts/Inter-SemiBold.ttf")),
        ("Phosphor", include_bytes!("../../assets/fonts/Phosphor.ttf")),
    ] {
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(bytes)));
    }
    // egui's own fonts stay behind Inter for the scripts and symbols Inter lacks.
    let fallbacks = fonts.families[&FontFamily::Proportional].clone();
    let family = |first: &str| std::iter::once(first.to_owned()).chain(fallbacks.iter().cloned()).collect();
    fonts.families.insert(FontFamily::Proportional, family("Inter"));
    fonts.families.insert(semibold(), family("Inter-SemiBold"));
    fonts.families.insert(icons(), vec!["Phosphor".into()]);
    fonts
}

fn visuals(theme: Theme, p: &Palette) -> Visuals {
    let widget = |fill: Color32, stroke: Color32| WidgetVisuals {
        bg_fill: fill,
        weak_bg_fill: fill,
        bg_stroke: Stroke::new(1.0, stroke),
        fg_stroke: Stroke::new(1.0, p.text),
        corner_radius: CornerRadius::same(7),
        expansion: 0.0,
    };
    let shadow = |offset: i8, blur: u8, alpha: u8| Shadow { offset: [0, offset], blur, spread: 0, color: Color32::from_black_alpha(alpha) };
    let dark = theme == Theme::Dark;
    let mut v = theme.default_visuals();
    v.widgets.noninteractive = widget(p.win, p.line);
    v.widgets.inactive = widget(p.pane, p.line);
    v.widgets.hovered = widget(p.line, p.line);
    v.widgets.active = widget(p.track, p.muted);
    v.widgets.open = v.widgets.hovered;
    v.weak_text_color = Some(p.muted);
    v.selection.bg_fill = p.accent.gamma_multiply(if dark { 0.45 } else { 0.25 });
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.hyperlink_color = p.accent;
    v.faint_bg_color = p.pane;
    v.extreme_bg_color = p.field;
    v.code_bg_color = p.pane;
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.err;
    v.window_fill = p.win;
    v.panel_fill = p.win;
    v.window_stroke = Stroke::new(1.0, p.line);
    v.window_corner_radius = CornerRadius::same(10);
    v.window_shadow = shadow(16, 40, if dark { 110 } else { 36 });
    v.menu_corner_radius = CornerRadius::same(8);
    v.popup_shadow = shadow(4, 14, if dark { 80 } else { 22 });
    v
}
