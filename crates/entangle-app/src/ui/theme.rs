use std::f32::consts::FRAC_PI_4;

use iced::font::Weight;
use iced::gradient;
use iced::theme::Palette;
use iced::widget::{
    button, checkbox, container, progress_bar, rule, scrollable, slider, text_input, toggler,
};
use iced::{Background, Border, Color, Font, Radians, Shadow, Theme, Vector};

// ============================================================================
// Semantic UI Palette (Entangle Midnight Dark & Entangle Daylight Light)
// ============================================================================

#[derive(Debug, Clone, Copy)]
pub struct UiPalette {
    pub is_dark: bool,

    // Canvas & Surfaces
    pub bg_canvas_top: Color,
    pub bg_canvas_bottom: Color,
    pub bg_root: Color,
    pub bg_surface: Color,
    pub bg_elevated: Color,
    pub bg_inset: Color,
    pub bg_row_alt: Color,
    pub bg_row_stripe: Color,

    // Hero PIN Card
    pub hero_grad_start: Color,
    pub hero_grad_end: Color,
    pub hero_border: Color,
    pub hero_shadow: Color,

    // Borders
    pub border_subtle: Color,
    pub border_strong: Color,
    pub border_inset: Color,

    // Shadows
    pub shadow_sidebar: Color,
    pub shadow_card: Color,
    pub shadow_popover: Color,
    pub shadow_floating: Color,
    pub shadow_tooltip: Color,

    // Overlays & Bars
    pub toolbar_bg: Color,
    pub popover_bg: Color,
    pub floating_pill_bg: Color,
    pub floating_pill_border: Color,
    pub tooltip_bg: Color,
    pub waiting_overlay_bg: Color,

    // Typography
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub text_error: Color,
    pub text_danger_ghost: Color,
    pub text_danger_ghost_hover: Color,

    // Accents & Status
    pub accent_blue: Color,
    pub accent_blue_deep: Color,
    pub accent_blue_light: Color,
    pub accent_cyan: Color,
    pub accent_sky: Color,
    pub accent_indigo: Color,
    pub accent_green: Color,
    pub accent_amber: Color,
    pub accent_red: Color,

    // Interactive States
    pub primary_hover_start: Color,
    pub primary_hover_end: Color,
    pub primary_pressed: Color,
    pub primary_disabled_bg: Color,
    pub secondary_hover_bg: Color,
    pub secondary_pressed_bg: Color,
    pub ghost_hover_bg: Color,
    pub ghost_pressed_bg: Color,
    pub tab_hover_bg: Color,
    pub toolbar_hover_bg: Color,
    pub toolbar_pressed_bg: Color,
    pub popover_card_hover_bg: Color,
    pub popover_card_pressed_bg: Color,
    pub chip_hover_bg: Color,
    pub count_chip_inactive_bg: Color,

    // Inputs & Controls
    pub input_bg: Color,
    pub input_hover_bg: Color,
    pub input_focus_bg: Color,
    pub input_disabled_bg: Color,
    pub toggler_off_bg: Color,
    pub toggler_off_hover_bg: Color,
    pub toggler_off_knob: Color,
    pub checkbox_unchecked_bg: Color,
    pub slider_rail_bg: Color,
    pub progress_track_bg: Color,
    pub progress_border: Color,
    pub scrollbar_idle: Color,
    pub scrollbar_hover: Color,
    pub toolbar_divider: Color,
}

/// Deep Midnight Tech Palette (derived directly from assets/icon.svg)
pub const DARK_PALETTE: UiPalette = UiPalette {
    is_dark: true,

    bg_canvas_top: Color::from_rgb(0.039, 0.063, 0.118),    // #0A101E
    bg_canvas_bottom: Color::from_rgb(0.024, 0.039, 0.075), // #060A13
    bg_root: Color::from_rgb(0.031, 0.051, 0.098),          // #080D19
    bg_surface: Color::from_rgb(0.055, 0.086, 0.153),       // #0E1627
    bg_elevated: Color::from_rgb(0.082, 0.125, 0.220),      // #152038
    bg_inset: Color::from_rgb(0.031, 0.055, 0.106),         // #080E1B
    bg_row_alt: Color::from_rgb(0.067, 0.102, 0.176),       // #111A2D
    bg_row_stripe: Color::from_rgba(0.082, 0.125, 0.220, 0.32),

    hero_grad_start: Color::from_rgb(0.086, 0.145, 0.267), // #162544
    hero_grad_end: Color::from_rgb(0.051, 0.086, 0.161),   // #0D1629
    hero_border: Color::from_rgba(0.220, 0.741, 0.973, 0.30),
    hero_shadow: Color::from_rgba(0.020, 0.055, 0.145, 0.40),

    border_subtle: Color::from_rgb(0.114, 0.173, 0.290), // #1D2C4A
    border_strong: Color::from_rgb(0.169, 0.251, 0.408), // #2B4068
    border_inset: Color::from_rgb(0.102, 0.153, 0.259),  // #1A2742

    shadow_sidebar: Color::from_rgba(0.008, 0.016, 0.043, 0.45),
    shadow_card: Color::from_rgba(0.008, 0.016, 0.043, 0.38),
    shadow_popover: Color::from_rgba(0.0, 0.0, 0.0, 0.60),
    shadow_floating: Color::from_rgba(0.0, 0.0, 0.0, 0.55),
    shadow_tooltip: Color::from_rgba(0.0, 0.0, 0.0, 0.45),

    toolbar_bg: Color::from_rgba(0.043, 0.071, 0.133, 0.98),
    popover_bg: Color::from_rgba(0.047, 0.078, 0.149, 0.98),
    floating_pill_bg: Color::from_rgba(0.047, 0.078, 0.149, 0.95),
    floating_pill_border: Color::from_rgba(0.220, 0.741, 0.973, 0.35),
    tooltip_bg: Color::from_rgb(0.071, 0.110, 0.196),
    waiting_overlay_bg: Color::from_rgba(0.055, 0.086, 0.153, 0.92),

    text_primary: Color::from_rgb(0.945, 0.961, 0.976), // #F1F5F9
    text_secondary: Color::from_rgb(0.580, 0.639, 0.722), // #94A3B8
    text_muted: Color::from_rgb(0.392, 0.455, 0.545),   // #64748B
    text_error: Color::from_rgb(0.990, 0.720, 0.720),   // #FCB8B8
    text_danger_ghost: Color::from_rgb(0.970, 0.480, 0.480),
    text_danger_ghost_hover: Color::from_rgb(0.990, 0.580, 0.580),

    accent_blue: Color::from_rgb(0.231, 0.510, 0.965),       // #3B82F6
    accent_blue_deep: Color::from_rgb(0.145, 0.388, 0.922),  // #2563EB
    accent_blue_light: Color::from_rgb(0.376, 0.647, 0.980), // #60A5FA
    accent_cyan: Color::from_rgb(0.133, 0.827, 0.933),       // #22D3EE
    accent_sky: Color::from_rgb(0.220, 0.741, 0.973),        // #38BDF8
    accent_indigo: Color::from_rgb(0.506, 0.549, 0.973),     // #818CF8
    accent_green: Color::from_rgb(0.063, 0.725, 0.506),      // #10B981
    accent_amber: Color::from_rgb(0.961, 0.620, 0.043),      // #F59E0B
    accent_red: Color::from_rgb(0.937, 0.267, 0.267),        // #EF4444

    primary_hover_start: Color::from_rgb(0.20, 0.46, 0.96),
    primary_hover_end: Color::from_rgb(0.32, 0.62, 1.0),
    primary_pressed: Color::from_rgb(0.12, 0.33, 0.80),
    primary_disabled_bg: Color::from_rgb(0.11, 0.16, 0.25),
    secondary_hover_bg: Color::from_rgb(0.114, 0.173, 0.294),
    secondary_pressed_bg: Color::from_rgb(0.067, 0.102, 0.180),
    ghost_hover_bg: Color::from_rgba(0.169, 0.251, 0.408, 0.45),
    ghost_pressed_bg: Color::from_rgba(0.114, 0.173, 0.290, 0.55),
    tab_hover_bg: Color::from_rgba(0.114, 0.173, 0.290, 0.50),
    toolbar_hover_bg: Color::from_rgb(0.118, 0.180, 0.306),
    toolbar_pressed_bg: Color::from_rgb(0.071, 0.110, 0.192),
    popover_card_hover_bg: Color::from_rgb(0.106, 0.161, 0.275),
    popover_card_pressed_bg: Color::from_rgb(0.067, 0.102, 0.180),
    chip_hover_bg: Color::from_rgb(0.114, 0.173, 0.290),
    count_chip_inactive_bg: Color::from_rgba(0.114, 0.173, 0.290, 0.55),

    input_bg: Color::from_rgb(0.031, 0.055, 0.106),
    input_hover_bg: Color::from_rgb(0.031, 0.055, 0.106),
    input_focus_bg: Color::from_rgb(0.039, 0.067, 0.129),
    input_disabled_bg: Color::from_rgb(0.027, 0.043, 0.082),
    toggler_off_bg: Color::from_rgb(0.106, 0.157, 0.263),
    toggler_off_hover_bg: Color::from_rgb(0.145, 0.212, 0.345),
    toggler_off_knob: Color::from_rgb(0.75, 0.81, 0.89),
    checkbox_unchecked_bg: Color::from_rgb(0.031, 0.055, 0.106),
    slider_rail_bg: Color::from_rgb(0.114, 0.173, 0.290),
    progress_track_bg: Color::from_rgb(0.075, 0.118, 0.200),
    progress_border: Color::from_rgba(0.169, 0.251, 0.408, 0.45),
    scrollbar_idle: Color::from_rgba(0.231, 0.345, 0.545, 0.32),
    scrollbar_hover: Color::from_rgba(0.376, 0.647, 0.980, 0.55),
    toolbar_divider: Color::from_rgba(0.169, 0.251, 0.408, 0.70),
};

/// Crisp Daylight Tech Palette (cool airy slate-white sister palette to Midnight)
pub const LIGHT_PALETTE: UiPalette = UiPalette {
    is_dark: false,

    bg_canvas_top: Color::from_rgb(0.945, 0.961, 0.980),    // #F1F5FA
    bg_canvas_bottom: Color::from_rgb(0.902, 0.933, 0.973), // #E6EEF8
    bg_root: Color::from_rgb(0.933, 0.953, 0.976),          // #EEF3F9
    bg_surface: Color::from_rgb(1.0, 1.0, 1.0),             // #FFFFFF
    bg_elevated: Color::from_rgb(0.945, 0.961, 0.976),      // #F1F5F9
    bg_inset: Color::from_rgb(0.957, 0.969, 0.984),         // #F4F7FB
    bg_row_alt: Color::from_rgb(0.973, 0.980, 0.988),       // #F8FAFC
    bg_row_stripe: Color::from_rgba(0.059, 0.090, 0.165, 0.035),

    hero_grad_start: Color::from_rgb(0.922, 0.957, 1.0), // #EBF4FF
    hero_grad_end: Color::from_rgb(0.875, 0.933, 1.0),   // #DFEEFF
    hero_border: Color::from_rgba(0.145, 0.388, 0.922, 0.28),
    hero_shadow: Color::from_rgba(0.145, 0.388, 0.922, 0.10),

    border_subtle: Color::from_rgb(0.863, 0.898, 0.941), // #DCE5F0
    border_strong: Color::from_rgb(0.722, 0.784, 0.863), // #B8C8DC
    border_inset: Color::from_rgb(0.886, 0.918, 0.957),  // #E2EAF4

    shadow_sidebar: Color::from_rgba(0.059, 0.090, 0.165, 0.075),
    shadow_card: Color::from_rgba(0.059, 0.090, 0.165, 0.065),
    shadow_popover: Color::from_rgba(0.059, 0.090, 0.165, 0.16),
    shadow_floating: Color::from_rgba(0.059, 0.090, 0.165, 0.14),
    shadow_tooltip: Color::from_rgba(0.059, 0.090, 0.165, 0.14),

    toolbar_bg: Color::from_rgba(1.0, 1.0, 1.0, 0.97),
    popover_bg: Color::from_rgba(1.0, 1.0, 1.0, 0.98),
    floating_pill_bg: Color::from_rgba(1.0, 1.0, 1.0, 0.96),
    floating_pill_border: Color::from_rgba(0.145, 0.388, 0.922, 0.28),
    tooltip_bg: Color::from_rgb(1.0, 1.0, 1.0),
    waiting_overlay_bg: Color::from_rgba(1.0, 1.0, 1.0, 0.96),

    text_primary: Color::from_rgb(0.059, 0.090, 0.165),   // #0F172A
    text_secondary: Color::from_rgb(0.278, 0.333, 0.412), // #475569
    text_muted: Color::from_rgb(0.392, 0.455, 0.545),     // #64748B
    text_error: Color::from_rgb(0.725, 0.110, 0.110),     // #B91C1C
    text_danger_ghost: Color::from_rgb(0.863, 0.149, 0.149), // #DC2626
    text_danger_ghost_hover: Color::from_rgb(0.725, 0.110, 0.110), // #B91C1C

    accent_blue: Color::from_rgb(0.145, 0.388, 0.922),       // #2563EB
    accent_blue_deep: Color::from_rgb(0.114, 0.306, 0.847),  // #1D4ED8
    accent_blue_light: Color::from_rgb(0.231, 0.510, 0.965), // #3B82F6
    accent_cyan: Color::from_rgb(0.031, 0.569, 0.698),       // #0891B2
    accent_sky: Color::from_rgb(0.008, 0.518, 0.780),        // #0284C7
    accent_indigo: Color::from_rgb(0.310, 0.275, 0.898),     // #4F46E5
    accent_green: Color::from_rgb(0.020, 0.588, 0.412),      // #059669
    accent_amber: Color::from_rgb(0.851, 0.467, 0.024),      // #D97706
    accent_red: Color::from_rgb(0.863, 0.149, 0.149),        // #DC2626

    primary_hover_start: Color::from_rgb(0.145, 0.388, 0.922),
    primary_hover_end: Color::from_rgb(0.231, 0.510, 0.965),
    primary_pressed: Color::from_rgb(0.094, 0.255, 0.725),
    primary_disabled_bg: Color::from_rgb(0.886, 0.910, 0.941),
    secondary_hover_bg: Color::from_rgb(0.886, 0.910, 0.941), // #E2E8F0
    secondary_pressed_bg: Color::from_rgb(0.800, 0.835, 0.882), // #CBD5E1
    ghost_hover_bg: Color::from_rgba(0.059, 0.090, 0.165, 0.06),
    ghost_pressed_bg: Color::from_rgba(0.059, 0.090, 0.165, 0.11),
    tab_hover_bg: Color::from_rgba(0.059, 0.090, 0.165, 0.05),
    toolbar_hover_bg: Color::from_rgb(0.886, 0.910, 0.941),
    toolbar_pressed_bg: Color::from_rgb(0.800, 0.835, 0.882),
    popover_card_hover_bg: Color::from_rgb(0.945, 0.961, 0.976),
    popover_card_pressed_bg: Color::from_rgb(0.886, 0.910, 0.941),
    chip_hover_bg: Color::from_rgb(0.886, 0.910, 0.941),
    count_chip_inactive_bg: Color::from_rgba(0.059, 0.090, 0.165, 0.07),

    input_bg: Color::from_rgb(1.0, 1.0, 1.0),
    input_hover_bg: Color::from_rgb(1.0, 1.0, 1.0),
    input_focus_bg: Color::from_rgb(1.0, 1.0, 1.0),
    input_disabled_bg: Color::from_rgb(0.945, 0.961, 0.976),
    toggler_off_bg: Color::from_rgb(0.800, 0.835, 0.882), // #CBD5E1
    toggler_off_hover_bg: Color::from_rgb(0.580, 0.639, 0.722), // #94A3B8
    toggler_off_knob: Color::WHITE,
    checkbox_unchecked_bg: Color::from_rgb(1.0, 1.0, 1.0),
    slider_rail_bg: Color::from_rgb(0.800, 0.835, 0.882),
    progress_track_bg: Color::from_rgb(0.886, 0.910, 0.941),
    progress_border: Color::from_rgba(0.059, 0.090, 0.165, 0.08),
    scrollbar_idle: Color::from_rgba(0.278, 0.333, 0.412, 0.24),
    scrollbar_hover: Color::from_rgba(0.145, 0.388, 0.922, 0.48),
    toolbar_divider: Color::from_rgba(0.059, 0.090, 0.165, 0.14),
};

// ============================================================================
// Typography Helpers
// ============================================================================

pub const FONT_MEDIUM: Font = Font {
    weight: Weight::Medium,
    ..Font::DEFAULT
};

pub const FONT_SEMIBOLD: Font = Font {
    weight: Weight::Semibold,
    ..Font::DEFAULT
};

pub const FONT_BOLD: Font = Font {
    weight: Weight::Bold,
    ..Font::DEFAULT
};

pub const FONT_MONO: Font = Font::MONOSPACE;

pub const FONT_MONO_BOLD: Font = Font {
    weight: Weight::Bold,
    ..Font::MONOSPACE
};

pub const fn palette(is_dark: bool) -> &'static UiPalette {
    if is_dark {
        &DARK_PALETTE
    } else {
        &LIGHT_PALETTE
    }
}

pub fn palette_for(theme: &Theme) -> &'static UiPalette {
    palette(theme.extended_palette().is_dark)
}

/// Custom Iced Theme so every native widget inherits either Midnight (dark) or Daylight (light).
pub fn entangle_theme(is_dark: bool) -> Theme {
    let p = palette(is_dark);
    Theme::custom(
        if is_dark {
            "Entangle Midnight"
        } else {
            "Entangle Daylight"
        },
        Palette {
            background: p.bg_root,
            text: p.text_primary,
            primary: p.accent_blue,
            success: p.accent_green,
            warning: p.accent_amber,
            danger: p.accent_red,
        },
    )
}

fn linear_grad(angle: f32, start: Color, end: Color) -> Background {
    gradient::Linear::new(Radians(angle))
        .add_stop(0.0, start)
        .add_stop(1.0, end)
        .into()
}

// ============================================================================
// Container Styles
// ============================================================================

pub fn root_container(theme: &Theme) -> container::Style {
    let p = palette_for(theme);
    container::Style {
        background: Some(linear_grad(
            std::f32::consts::PI,
            p.bg_canvas_top,
            p.bg_canvas_bottom,
        )),
        text_color: Some(p.text_primary),
        ..Default::default()
    }
}

/// Dedicated neutral-dark stage backdrop behind the remote desktop video canvas so letterbox
/// edges never glare white in light mode while keeping toolbars and overlays theme-adaptive.
pub fn session_canvas_container(theme: &Theme) -> container::Style {
    let p = palette_for(theme);
    container::Style {
        background: Some(Color::from_rgb(0.039, 0.063, 0.118).into()),
        text_color: Some(p.text_primary),
        ..Default::default()
    }
}

pub fn sidebar_container(theme: &Theme) -> container::Style {
    let p = palette_for(theme);
    container::Style {
        background: Some(p.bg_surface.into()),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border_subtle,
            width: 1.0,
            radius: 16.0.into(),
        },
        shadow: Shadow {
            color: p.shadow_sidebar,
            offset: Vector::new(0.0, 8.0),
            blur_radius: 20.0,
        },
        snap: true,
    }
}

pub fn card_container(theme: &Theme) -> container::Style {
    let p = palette_for(theme);
    container::Style {
        background: Some(p.bg_surface.into()),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border_subtle,
            width: 1.0,
            radius: 14.0.into(),
        },
        shadow: Shadow {
            color: p.shadow_card,
            offset: Vector::new(0.0, 6.0),
            blur_radius: 16.0,
        },
        snap: true,
    }
}

pub fn hero_card_container(theme: &Theme) -> container::Style {
    let p = palette_for(theme);
    container::Style {
        background: Some(linear_grad(FRAC_PI_4, p.hero_grad_start, p.hero_grad_end)),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.hero_border,
            width: 1.0,
            radius: 14.0.into(),
        },
        shadow: Shadow {
            color: p.hero_shadow,
            offset: Vector::new(0.0, 4.0),
            blur_radius: 14.0,
        },
        snap: true,
    }
}

pub fn inset_well_container(theme: &Theme) -> container::Style {
    let p = palette_for(theme);
    container::Style {
        background: Some(p.bg_inset.into()),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border_inset,
            width: 1.0,
            radius: 10.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn item_container(theme: &Theme) -> container::Style {
    let p = palette_for(theme);
    container::Style {
        background: Some(p.bg_row_alt.into()),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border_subtle,
            width: 1.0,
            radius: 10.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn list_row_container(striped: bool) -> impl Fn(&Theme) -> container::Style {
    move |theme: &Theme| {
        let p = palette_for(theme);
        container::Style {
            background: if striped {
                Some(p.bg_row_stripe.into())
            } else {
                None
            },
            text_color: Some(p.text_primary),
            border: Border {
                radius: 8.0.into(),
                ..Default::default()
            },
            snap: true,
            ..Default::default()
        }
    }
}

/// Multi-line alert / banner card with standard 12px rounded corners (never pill-distorted).
pub fn alert_card_container(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |theme: &Theme| {
        let p = palette_for(theme);
        let bg_alpha = if p.is_dark { 0.12 } else { 0.08 };
        let border_alpha = if p.is_dark { 0.38 } else { 0.30 };
        container::Style {
            background: Some(Color { a: bg_alpha, ..color }.into()),
            text_color: Some(p.text_primary),
            border: Border {
                color: Color {
                    a: border_alpha,
                    ..color
                },
                width: 1.0,
                radius: 12.0.into(),
            },
            snap: true,
            ..Default::default()
        }
    }
}

/// Compact single-line pill badge (radius 999).
pub fn badge_container(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |theme: &Theme| {
        let p = palette_for(theme);
        let bg_alpha = if p.is_dark { 0.14 } else { 0.10 };
        let border_alpha = if p.is_dark { 0.36 } else { 0.28 };
        container::Style {
            background: Some(Color { a: bg_alpha, ..color }.into()),
            text_color: Some(color),
            border: Border {
                color: Color {
                    a: border_alpha,
                    ..color
                },
                width: 1.0,
                radius: 999.0.into(),
            },
            snap: true,
            ..Default::default()
        }
    }
}

pub fn neutral_pill_container(theme: &Theme) -> container::Style {
    let p = palette_for(theme);
    container::Style {
        background: Some(p.bg_elevated.into()),
        text_color: Some(p.text_secondary),
        border: Border {
            color: p.border_subtle,
            width: 1.0,
            radius: 999.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn count_chip_container(active: bool) -> impl Fn(&Theme) -> container::Style {
    move |theme: &Theme| {
        let p = palette_for(theme);
        container::Style {
            background: Some(
                if active {
                    Color {
                        a: if p.is_dark { 0.32 } else { 0.14 },
                        ..p.accent_blue
                    }
                } else {
                    p.count_chip_inactive_bg
                }
                .into(),
            ),
            text_color: Some(if active {
                if p.is_dark {
                    p.text_primary
                } else {
                    p.accent_blue_deep
                }
            } else {
                p.text_secondary
            }),
            border: Border {
                radius: 999.0.into(),
                ..Default::default()
            },
            snap: true,
            ..Default::default()
        }
    }
}

pub fn os_avatar_container(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |theme: &Theme| {
        let p = palette_for(theme);
        let bg_alpha = if p.is_dark { 0.14 } else { 0.10 };
        let border_alpha = if p.is_dark { 0.28 } else { 0.24 };
        container::Style {
            background: Some(Color { a: bg_alpha, ..color }.into()),
            text_color: Some(color),
            border: Border {
                color: Color {
                    a: border_alpha,
                    ..color
                },
                width: 1.0,
                radius: 10.0.into(),
            },
            snap: true,
            ..Default::default()
        }
    }
}

pub fn status_dot_container(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |theme: &Theme| {
        let p = palette_for(theme);
        container::Style {
            background: Some(color.into()),
            border: Border {
                radius: 999.0.into(),
                ..Default::default()
            },
            shadow: Shadow {
                color: Color {
                    a: if p.is_dark { 0.55 } else { 0.32 },
                    ..color
                },
                offset: Vector::new(0.0, 0.0),
                blur_radius: 6.0,
            },
            snap: true,
            ..Default::default()
        }
    }
}

pub fn toolbar_container(theme: &Theme) -> container::Style {
    let p = palette_for(theme);
    container::Style {
        background: Some(p.toolbar_bg.into()),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border_subtle,
            width: 1.0,
            radius: 0.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn toolbar_popover_container(theme: &Theme) -> container::Style {
    let p = palette_for(theme);
    container::Style {
        background: Some(p.popover_bg.into()),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border_strong,
            width: 1.0,
            radius: 12.0.into(),
        },
        shadow: Shadow {
            color: p.shadow_popover,
            offset: Vector::new(0.0, 10.0),
            blur_radius: 28.0,
        },
        snap: true,
    }
}

pub fn floating_pill_container(theme: &Theme) -> container::Style {
    let p = palette_for(theme);
    container::Style {
        background: Some(p.floating_pill_bg.into()),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.floating_pill_border,
            width: 1.0,
            radius: 12.0.into(),
        },
        shadow: Shadow {
            color: p.shadow_floating,
            offset: Vector::new(0.0, 8.0),
            blur_radius: 22.0,
        },
        snap: true,
    }
}

pub fn tooltip_container(theme: &Theme) -> container::Style {
    let p = palette_for(theme);
    container::Style {
        background: Some(p.tooltip_bg.into()),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border_strong,
            width: 1.0,
            radius: 8.0.into(),
        },
        shadow: Shadow {
            color: p.shadow_tooltip,
            offset: Vector::new(0.0, 4.0),
            blur_radius: 12.0,
        },
        snap: true,
    }
}

pub fn empty_icon_container(theme: &Theme) -> container::Style {
    let p = palette_for(theme);
    container::Style {
        background: Some(p.bg_elevated.into()),
        border: Border {
            color: p.border_subtle,
            width: 1.0,
            radius: 14.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn waiting_overlay_container(theme: &Theme) -> container::Style {
    let p = palette_for(theme);
    container::Style {
        background: Some(p.waiting_overlay_bg.into()),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border_strong,
            width: 1.0,
            radius: 16.0.into(),
        },
        shadow: Shadow {
            color: p.shadow_popover,
            offset: Vector::new(0.0, 10.0),
            blur_radius: 28.0,
        },
        snap: true,
    }
}

// ============================================================================
// Button Styles
// ============================================================================

pub fn primary_button(theme: &Theme, status: button::Status) -> button::Style {
    let p = palette_for(theme);
    let (bg, border_color, text_color) = match status {
        button::Status::Hovered => (
            linear_grad(FRAC_PI_4, p.primary_hover_start, p.primary_hover_end),
            Color {
                a: 0.55,
                ..p.accent_blue_light
            },
            Color::WHITE,
        ),
        button::Status::Pressed => (
            Background::Color(p.primary_pressed),
            Color {
                a: 0.35,
                ..p.accent_blue_light
            },
            Color::WHITE,
        ),
        button::Status::Disabled => (
            Background::Color(p.primary_disabled_bg),
            p.border_subtle,
            p.text_muted,
        ),
        button::Status::Active => (
            linear_grad(FRAC_PI_4, p.accent_blue_deep, p.accent_blue),
            Color {
                a: 0.42,
                ..p.accent_blue_light
            },
            Color::WHITE,
        ),
    };
    button::Style {
        background: Some(bg),
        text_color,
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 9.0.into(),
        },
        shadow: if matches!(status, button::Status::Disabled) {
            Shadow::default()
        } else {
            Shadow {
                color: Color {
                    a: if p.is_dark { 0.28 } else { 0.22 },
                    ..p.accent_blue_deep
                },
                offset: Vector::new(0.0, 3.0),
                blur_radius: 10.0,
            }
        },
        snap: true,
    }
}

pub fn secondary_button(theme: &Theme, status: button::Status) -> button::Style {
    let p = palette_for(theme);
    let (bg, border_color) = match status {
        button::Status::Hovered => (p.secondary_hover_bg, p.border_strong),
        button::Status::Pressed => (p.secondary_pressed_bg, p.border_subtle),
        button::Status::Disabled => (p.bg_inset, p.border_inset),
        button::Status::Active => (p.bg_elevated, p.border_subtle),
    };
    button::Style {
        background: Some(bg.into()),
        text_color: if matches!(status, button::Status::Disabled) {
            p.text_muted
        } else {
            p.text_primary
        },
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 8.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn ghost_button(theme: &Theme, status: button::Status) -> button::Style {
    let p = palette_for(theme);
    let (bg, border_color, text_color) = match status {
        button::Status::Hovered => (
            Some(p.ghost_hover_bg.into()),
            p.border_subtle,
            p.text_primary,
        ),
        button::Status::Pressed => (
            Some(p.ghost_pressed_bg.into()),
            p.border_subtle,
            p.text_primary,
        ),
        _ => (None, Color::TRANSPARENT, p.text_secondary),
    };
    button::Style {
        background: bg,
        text_color,
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 8.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn success_soft_button(theme: &Theme, status: button::Status) -> button::Style {
    let p = palette_for(theme);
    let alpha = match status {
        button::Status::Hovered => {
            if p.is_dark {
                0.24
            } else {
                0.18
            }
        }
        _ => {
            if p.is_dark {
                0.16
            } else {
                0.11
            }
        }
    };
    button::Style {
        background: Some(
            Color {
                a: alpha,
                ..p.accent_green
            }
            .into(),
        ),
        text_color: p.accent_green,
        border: Border {
            color: Color {
                a: if p.is_dark { 0.45 } else { 0.35 },
                ..p.accent_green
            },
            width: 1.0,
            radius: 8.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn danger_button(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => Color::from_rgb(0.95, 0.28, 0.28),
        button::Status::Pressed => Color::from_rgb(0.74, 0.16, 0.16),
        _ => Color::from_rgb(0.86, 0.20, 0.22),
    };
    button::Style {
        background: Some(bg.into()),
        text_color: Color::WHITE,
        border: Border {
            color: Color::from_rgba(1.0, 0.55, 0.55, 0.30),
            width: 1.0,
            radius: 8.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn danger_ghost_button(theme: &Theme, status: button::Status) -> button::Style {
    let p = palette_for(theme);
    let (bg, border_color, text_color) = match status {
        button::Status::Hovered => (
            Color {
                a: if p.is_dark { 0.20 } else { 0.13 },
                ..p.accent_red
            },
            Color {
                a: if p.is_dark { 0.55 } else { 0.45 },
                ..p.accent_red
            },
            p.text_danger_ghost_hover,
        ),
        button::Status::Pressed => (
            Color {
                a: if p.is_dark { 0.28 } else { 0.20 },
                ..p.accent_red
            },
            Color {
                a: if p.is_dark { 0.65 } else { 0.55 },
                ..p.accent_red
            },
            if p.is_dark {
                Color::WHITE
            } else {
                p.text_error
            },
        ),
        _ => (
            Color {
                a: if p.is_dark { 0.08 } else { 0.06 },
                ..p.accent_red
            },
            Color {
                a: 0.28,
                ..p.accent_red
            },
            p.text_danger_ghost,
        ),
    };
    button::Style {
        background: Some(bg.into()),
        text_color,
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 8.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn segmented_tab_button(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme: &Theme, status: button::Status| {
        let p = palette_for(theme);
        if active {
            if p.is_dark {
                button::Style {
                    background: Some(
                        Color {
                            a: 0.20,
                            ..p.accent_blue
                        }
                        .into(),
                    ),
                    text_color: p.text_primary,
                    border: Border {
                        color: Color {
                            a: 0.55,
                            ..p.accent_blue_light
                        },
                        width: 1.0,
                        radius: 8.0.into(),
                    },
                    snap: true,
                    ..Default::default()
                }
            } else {
                button::Style {
                    background: Some(p.bg_surface.into()),
                    text_color: p.accent_blue_deep,
                    border: Border {
                        color: Color {
                            a: 0.36,
                            ..p.accent_blue
                        },
                        width: 1.0,
                        radius: 8.0.into(),
                    },
                    shadow: Shadow {
                        color: Color::from_rgba(0.059, 0.090, 0.165, 0.08),
                        offset: Vector::new(0.0, 1.0),
                        blur_radius: 4.0,
                    },
                    snap: true,
                }
            }
        } else {
            let (bg, text_color) = match status {
                button::Status::Hovered => (Some(p.tab_hover_bg.into()), p.text_primary),
                _ => (None, p.text_secondary),
            };
            button::Style {
                background: bg,
                text_color,
                border: Border {
                    color: Color::TRANSPARENT,
                    width: 1.0,
                    radius: 8.0.into(),
                },
                snap: true,
                ..Default::default()
            }
        }
    }
}

pub fn toolbar_button(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme: &Theme, status: button::Status| {
        let p = palette_for(theme);
        if active {
            let alpha = match (p.is_dark, status) {
                (true, button::Status::Hovered) => 0.28,
                (true, _) => 0.20,
                (false, button::Status::Hovered) => 0.18,
                (false, _) => 0.12,
            };
            button::Style {
                background: Some(
                    Color {
                        a: alpha,
                        ..p.accent_blue
                    }
                    .into(),
                ),
                text_color: if p.is_dark {
                    p.accent_sky
                } else {
                    p.accent_blue_deep
                },
                border: Border {
                    color: Color {
                        a: if p.is_dark { 0.52 } else { 0.40 },
                        ..p.accent_blue_light
                    },
                    width: 1.0,
                    radius: 7.0.into(),
                },
                snap: true,
                ..Default::default()
            }
        } else {
            let (bg, border_color, text_color) = match status {
                button::Status::Hovered => (p.toolbar_hover_bg, p.border_strong, p.text_primary),
                button::Status::Pressed => (p.toolbar_pressed_bg, p.border_subtle, p.text_primary),
                _ => (p.bg_elevated, p.border_subtle, p.text_primary),
            };
            button::Style {
                background: Some(bg.into()),
                text_color,
                border: Border {
                    color: border_color,
                    width: 1.0,
                    radius: 7.0.into(),
                },
                snap: true,
                ..Default::default()
            }
        }
    }
}

pub fn toolbar_alert_button(accent: Color) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme: &Theme, status: button::Status| {
        let p = palette_for(theme);
        let alpha = match (p.is_dark, status) {
            (true, button::Status::Hovered) => 0.28,
            (true, button::Status::Pressed) => 0.34,
            (true, _) => 0.18,
            (false, button::Status::Hovered) => 0.18,
            (false, button::Status::Pressed) => 0.24,
            (false, _) => 0.11,
        };
        button::Style {
            background: Some(Color { a: alpha, ..accent }.into()),
            text_color: accent,
            border: Border {
                color: Color {
                    a: if p.is_dark { 0.55 } else { 0.42 },
                    ..accent
                },
                width: 1.0,
                radius: 7.0.into(),
            },
            snap: true,
            ..Default::default()
        }
    }
}

pub fn telemetry_pill_button(
    color: Color,
    open: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme: &Theme, status: button::Status| {
        let p = palette_for(theme);
        let alpha = if open {
            if p.is_dark { 0.24 } else { 0.16 }
        } else {
            match (p.is_dark, status) {
                (true, button::Status::Hovered) => 0.22,
                (true, button::Status::Pressed) => 0.28,
                (true, _) => 0.14,
                (false, button::Status::Hovered) => 0.15,
                (false, button::Status::Pressed) => 0.20,
                (false, _) => 0.09,
            }
        };
        let border_alpha = if open || matches!(status, button::Status::Hovered) {
            if p.is_dark { 0.60 } else { 0.46 }
        } else if p.is_dark {
            0.36
        } else {
            0.28
        };
        button::Style {
            background: Some(Color { a: alpha, ..color }.into()),
            text_color: color,
            border: Border {
                color: Color {
                    a: border_alpha,
                    ..color
                },
                width: 1.0,
                radius: 999.0.into(),
            },
            snap: true,
            ..Default::default()
        }
    }
}

pub fn popover_toggle_card(
    active: bool,
    accent: Color,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme: &Theme, status: button::Status| {
        let p = palette_for(theme);
        if active {
            let alpha = match (p.is_dark, status) {
                (true, button::Status::Hovered) => 0.22,
                (true, _) => 0.14,
                (false, button::Status::Hovered) => 0.14,
                (false, _) => 0.09,
            };
            button::Style {
                background: Some(Color { a: alpha, ..accent }.into()),
                text_color: p.text_primary,
                border: Border {
                    color: Color {
                        a: if p.is_dark { 0.52 } else { 0.38 },
                        ..accent
                    },
                    width: 1.0,
                    radius: 9.0.into(),
                },
                snap: true,
                ..Default::default()
            }
        } else {
            let (bg, border) = match status {
                button::Status::Hovered => (p.popover_card_hover_bg, p.border_strong),
                button::Status::Pressed => (p.popover_card_pressed_bg, p.border_subtle),
                _ => (p.bg_row_alt, p.border_subtle),
            };
            button::Style {
                background: Some(bg.into()),
                text_color: p.text_primary,
                border: Border {
                    color: border,
                    width: 1.0,
                    radius: 9.0.into(),
                },
                snap: true,
                ..Default::default()
            }
        }
    }
}

pub fn chip_button(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme: &Theme, status: button::Status| {
        let p = palette_for(theme);
        if active {
            button::Style {
                background: Some(linear_grad(FRAC_PI_4, p.accent_blue_deep, p.accent_blue)),
                text_color: Color::WHITE,
                border: Border {
                    color: Color {
                        a: 0.50,
                        ..p.accent_blue_light
                    },
                    width: 1.0,
                    radius: 7.0.into(),
                },
                snap: true,
                ..Default::default()
            }
        } else {
            let (bg, text_color) = match status {
                button::Status::Hovered => (p.chip_hover_bg, p.text_primary),
                _ => (p.bg_elevated, p.text_secondary),
            };
            button::Style {
                background: Some(bg.into()),
                text_color,
                border: Border {
                    color: p.border_subtle,
                    width: 1.0,
                    radius: 7.0.into(),
                },
                snap: true,
                ..Default::default()
            }
        }
    }
}

// ============================================================================
// Native Iced 0.14 Widget Styles
// ============================================================================

pub fn text_input_style(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let p = palette_for(theme);
    let (bg, border_color) = match status {
        text_input::Status::Focused { .. } => (p.input_focus_bg, p.accent_sky),
        text_input::Status::Hovered => (p.input_hover_bg, p.border_strong),
        text_input::Status::Disabled => (p.input_disabled_bg, p.border_inset),
        text_input::Status::Active => (p.input_bg, p.border_subtle),
    };
    text_input::Style {
        background: bg.into(),
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 9.0.into(),
        },
        icon: p.text_muted,
        placeholder: p.text_muted,
        value: p.text_primary,
        selection: Color {
            a: if p.is_dark { 0.35 } else { 0.24 },
            ..p.accent_blue
        },
    }
}

pub fn toggler_style(theme: &Theme, status: toggler::Status) -> toggler::Style {
    let p = palette_for(theme);
    let (is_toggled, is_hovered) = match status {
        toggler::Status::Active { is_toggled } => (is_toggled, false),
        toggler::Status::Hovered { is_toggled } => (is_toggled, true),
        toggler::Status::Disabled { is_toggled } => (is_toggled, false),
    };
    let background = if is_toggled {
        if is_hovered {
            p.accent_blue_light.into()
        } else {
            linear_grad(FRAC_PI_4, p.accent_blue_deep, p.accent_blue)
        }
    } else if is_hovered {
        p.toggler_off_hover_bg.into()
    } else {
        p.toggler_off_bg.into()
    };
    let bg_border = if is_toggled {
        Color {
            a: 0.55,
            ..p.accent_blue_light
        }
    } else {
        p.border_strong
    };
    toggler::Style {
        background,
        background_border_width: 1.0,
        background_border_color: bg_border,
        foreground: if is_toggled {
            Color::WHITE.into()
        } else {
            p.toggler_off_knob.into()
        },
        foreground_border_width: 0.0,
        foreground_border_color: Color::TRANSPARENT,
        text_color: Some(p.text_primary),
        border_radius: Some(999.0.into()),
        padding_ratio: 0.14,
    }
}

pub fn checkbox_style(theme: &Theme, status: checkbox::Status) -> checkbox::Style {
    let p = palette_for(theme);
    let (is_checked, is_hovered) = match status {
        checkbox::Status::Active { is_checked } => (is_checked, false),
        checkbox::Status::Hovered { is_checked } => (is_checked, true),
        checkbox::Status::Disabled { is_checked } => (is_checked, false),
    };
    checkbox::Style {
        background: if is_checked {
            if is_hovered {
                p.accent_blue_light.into()
            } else {
                p.accent_blue.into()
            }
        } else if is_hovered {
            p.bg_elevated.into()
        } else {
            p.checkbox_unchecked_bg.into()
        },
        icon_color: Color::WHITE,
        border: Border {
            color: if is_checked {
                p.accent_blue_light
            } else if is_hovered {
                p.border_strong
            } else {
                p.border_subtle
            },
            width: 1.0,
            radius: 5.0.into(),
        },
        text_color: Some(p.text_secondary),
    }
}

pub fn slider_style(theme: &Theme, status: slider::Status) -> slider::Style {
    let p = palette_for(theme);
    let handle_color = match status {
        slider::Status::Hovered | slider::Status::Dragged => {
            if p.is_dark {
                p.accent_cyan
            } else {
                p.accent_sky
            }
        }
        slider::Status::Active => Color::WHITE,
    };
    slider::Style {
        rail: slider::Rail {
            backgrounds: (
                linear_grad(0.0, p.accent_blue, p.accent_cyan),
                p.slider_rail_bg.into(),
            ),
            width: 4.0,
            border: Border {
                radius: 999.0.into(),
                ..Default::default()
            },
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle { radius: 6.5 },
            background: handle_color.into(),
            border_width: 2.0,
            border_color: p.accent_blue_deep,
        },
    }
}

pub fn progress_bar_style(accent: Color) -> impl Fn(&Theme) -> progress_bar::Style {
    move |theme: &Theme| {
        let p = palette_for(theme);
        progress_bar::Style {
            background: p.progress_track_bg.into(),
            bar: accent.into(),
            border: Border {
                color: p.progress_border,
                width: 0.5,
                radius: 999.0.into(),
            },
        }
    }
}

pub fn scrollable_style(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let p = palette_for(theme);
    let (v_hovered, h_hovered) = match status {
        scrollable::Status::Hovered {
            is_vertical_scrollbar_hovered,
            is_horizontal_scrollbar_hovered,
            ..
        } => (
            is_vertical_scrollbar_hovered,
            is_horizontal_scrollbar_hovered,
        ),
        scrollable::Status::Dragged {
            is_vertical_scrollbar_dragged,
            is_horizontal_scrollbar_dragged,
            ..
        } => (
            is_vertical_scrollbar_dragged,
            is_horizontal_scrollbar_dragged,
        ),
        scrollable::Status::Active { .. } => (false, false),
    };

    let make_rail = |hovered: bool| scrollable::Rail {
        background: None,
        border: Border::default(),
        scroller: scrollable::Scroller {
            background: if hovered {
                p.scrollbar_hover.into()
            } else {
                p.scrollbar_idle.into()
            },
            border: Border {
                radius: 999.0.into(),
                ..Default::default()
            },
        },
    };

    scrollable::Style {
        container: container::Style::default(),
        vertical_rail: make_rail(v_hovered),
        horizontal_rail: make_rail(h_hovered),
        gap: None,
        auto_scroll: scrollable::AutoScroll {
            background: p.bg_elevated.into(),
            border: Border {
                color: p.border_strong,
                width: 1.0,
                radius: 999.0.into(),
            },
            shadow: Shadow::default(),
            icon: p.text_primary,
        },
    }
}

pub fn slim_scrollbar() -> scrollable::Direction {
    scrollable::Direction::Vertical(
        scrollable::Scrollbar::new()
            .width(6)
            .margin(2)
            .scroller_width(5)
            .spacing(8),
    )
}

pub fn rule_style(theme: &Theme) -> rule::Style {
    let p = palette_for(theme);
    rule::Style {
        color: p.border_subtle,
        radius: 0.0.into(),
        fill_mode: rule::FillMode::Full,
        snap: true,
    }
}

pub fn toolbar_divider_style(theme: &Theme) -> rule::Style {
    let p = palette_for(theme);
    rule::Style {
        color: p.toolbar_divider,
        radius: 0.0.into(),
        fill_mode: rule::FillMode::Padded(4),
        snap: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entangle_themes_preserve_dark_and_light_polarity() {
        let dark = entangle_theme(true);
        let light = entangle_theme(false);

        assert!(dark.extended_palette().is_dark);
        assert!(!light.extended_palette().is_dark);
        assert!(palette_for(&dark).is_dark);
        assert!(!palette_for(&light).is_dark);
    }
}
