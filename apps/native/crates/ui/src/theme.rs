use gpui::{App, FontWeight, Hsla, px, rgb};
use gpui_base::{SemanticThemeTokens, ShadowTokens, Theme};

/// MoonSnap's Obsidian Glass roles, translated from `apps/desktop/src/styles.css`.
/// Graphite is the primary accent; teal remains a secondary status color only.
#[derive(Clone, Copy)]
pub struct MoonSnapPalette {
    pub app_background: Hsla,
    pub canvas: Hsla,
    pub titlebar_top: Hsla,
    pub titlebar_bottom: Hsla,
    pub rail: Hsla,
    pub surface: Hsla,
    pub surface_hover: Hsla,
    pub surface_pressed: Hsla,
    pub surface_selected: Hsla,
    pub text: Hsla,
    pub text_muted: Hsla,
    pub text_subtle: Hsla,
    pub text_faint: Hsla,
    pub border: Hsla,
    pub border_light: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_text: Hsla,
    pub secondary_accent: Hsla,
    pub danger: Hsla,
    pub danger_hover: Hsla,
    pub focus_ring: Hsla,
}

pub fn palette() -> MoonSnapPalette {
    MoonSnapPalette {
        app_background: rgb(0x101012).into(),
        canvas: rgb(0x0b0b0d).into(),
        titlebar_top: rgb(0x1b1b1e).into(),
        titlebar_bottom: rgb(0x121215).into(),
        rail: rgb(0x0d0d10).into(),
        surface: rgb(0x1f1f23).into(),
        surface_hover: rgb(0x2e2d30).into(),
        surface_pressed: rgb(0x3b3a3e).into(),
        surface_selected: rgb(0xffffff).alpha(0.08).into(),
        text: rgb(0xfafafa).into(),
        text_muted: rgb(0xb5b2ae).into(),
        text_subtle: rgb(0x888580).into(),
        text_faint: rgb(0x65615d).into(),
        border: rgb(0xffffff).alpha(0.08).into(),
        border_light: rgb(0xffffff).alpha(0.14).into(),
        accent: rgb(0x9ca3af).into(),
        accent_hover: rgb(0xc8ccd3).into(),
        accent_text: rgb(0xffffff).into(),
        secondary_accent: rgb(0x2dd4bf).into(),
        danger: rgb(0xef4444).into(),
        danger_hover: rgb(0xf15d5d).into(),
        focus_ring: rgb(0xc8ccd3).into(),
    }
}

pub fn install_theme(cx: &mut App) {
    let palette = palette();
    let mut tokens = SemanticThemeTokens::default();
    tokens.colors.background = palette.app_background;
    tokens.colors.foreground = palette.text;
    tokens.colors.surface = palette.surface;
    tokens.colors.surface_foreground = palette.text;
    tokens.colors.primary = palette.accent;
    tokens.colors.primary_foreground = palette.accent_text;
    tokens.colors.secondary = palette.surface_hover;
    tokens.colors.secondary_foreground = palette.text;
    tokens.colors.muted = palette.surface;
    tokens.colors.muted_foreground = palette.text_muted;
    tokens.colors.accent = palette.surface_selected;
    tokens.colors.accent_foreground = palette.text;
    tokens.colors.destructive = palette.danger;
    tokens.colors.destructive_foreground = palette.text;
    tokens.colors.border = palette.border;
    tokens.colors.input = palette.surface_hover;
    tokens.colors.ring = palette.focus_ring;
    tokens.radius.sm = px(6.);
    tokens.radius.md = px(9.);
    tokens.radius.lg = px(18.);
    tokens.typography.xs.weight = FontWeight::NORMAL;
    tokens.typography.sm.weight = FontWeight::NORMAL;
    tokens.typography.md.weight = FontWeight::MEDIUM;
    tokens.shadow = ShadowTokens::elevations(rgb(0x000000).alpha(0.32).into());

    gpui_component::Theme::change(gpui_component::ThemeMode::Dark, None, cx);
    gpui_component::Theme::global_mut(cx).apply_semantic_tokens(&tokens);
    Theme::global_mut(cx).tokens = tokens;
}
