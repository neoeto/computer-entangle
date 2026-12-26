use std::f32::consts::FRAC_PI_4;

use iced::font::Weight;
use iced::gradient;
use iced::theme::Palette;
use iced::widget::{
    button, checkbox, container, progress_bar, rule, scrollable, slider, text_input, toggler,
};
use iced::{Background, Border, Color, Font, Radians, Shadow, Theme, Vector};

// ============================================================================
// Deep Midnight Tech Palette (derived directly from assets/icon.svg)
// ============================================================================

pub const BG_CANVAS_TOP: Color = Color::from_rgb(0.039, 0.063, 0.118); // #0A101E
pub const BG_CANVAS_BOTTOM: Color = Color::from_rgb(0.024, 0.039, 0.075); // #060A13
pub const BG_ROOT: Color = Color::from_rgb(0.031, 0.051, 0.098); // #080D19
pub const BG_SURFACE: Color = Color::from_rgb(0.055, 0.086, 0.153); // #0E1627
pub const BG_ELEVATED: Color = Color::from_rgb(0.082, 0.125, 0.220); // #152038
pub const BG_INSET: Color = Color::from_rgb(0.031, 0.055, 0.106); // #080E1B
pub const BG_ROW_ALT: Color = Color::from_rgb(0.067, 0.102, 0.176); // #111A2D

pub const HERO_GRAD_START: Color = Color::from_rgb(0.086, 0.145, 0.267); // #162544
pub const HERO_GRAD_END: Color = Color::from_rgb(0.051, 0.086, 0.161); // #0D1629

pub const BORDER_SUBTLE: Color = Color::from_rgb(0.114, 0.173, 0.290); // #1D2C4A
pub const BORDER_STRONG: Color = Color::from_rgb(0.169, 0.251, 0.408); // #2B4068
pub const BORDER_INSET: Color = Color::from_rgb(0.102, 0.153, 0.259); // #1A2742

pub const TEXT_PRIMARY: Color = Color::from_rgb(0.945, 0.961, 0.976); // #F1F5F9
pub const TEXT_SECONDARY: Color = Color::from_rgb(0.580, 0.639, 0.722); // #94A3B8
pub const TEXT_MUTED: Color = Color::from_rgb(0.392, 0.455, 0.545); // #64748B

pub const ACCENT_BLUE: Color = Color::from_rgb(0.231, 0.510, 0.965); // #3B82F6
pub const ACCENT_BLUE_DEEP: Color = Color::from_rgb(0.145, 0.388, 0.922); // #2563EB
pub const ACCENT_BLUE_LIGHT: Color = Color::from_rgb(0.376, 0.647, 0.980); // #60A5FA
pub const ACCENT_CYAN: Color = Color::from_rgb(0.133, 0.827, 0.933); // #22D3EE
pub const ACCENT_SKY: Color = Color::from_rgb(0.220, 0.741, 0.973); // #38BDF8
pub const ACCENT_INDIGO: Color = Color::from_rgb(0.506, 0.549, 0.973); // #818CF8

pub const ACCENT_GREEN: Color = Color::from_rgb(0.063, 0.725, 0.506); // #10B981
pub const ACCENT_AMBER: Color = Color::from_rgb(0.961, 0.620, 0.043); // #F59E0B
pub const ACCENT_RED: Color = Color::from_rgb(0.937, 0.267, 0.267); // #EF4444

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

/// Custom Iced Theme so every native widget inherits our Midnight palette by default.
pub fn entangle_theme() -> Theme {
    Theme::custom(
        "Entangle Midnight",
        Palette {
            background: BG_ROOT,
            text: TEXT_PRIMARY,
            primary: ACCENT_BLUE,
            success: ACCENT_GREEN,
            warning: ACCENT_AMBER,
            danger: ACCENT_RED,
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

pub fn root_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(linear_grad(
            std::f32::consts::PI,
            BG_CANVAS_TOP,
            BG_CANVAS_BOTTOM,
        )),
        text_color: Some(TEXT_PRIMARY),
        ..Default::default()
    }
}

pub fn sidebar_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_SURFACE.into()),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 16.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.008, 0.016, 0.043, 0.45),
            offset: Vector::new(0.0, 8.0),
            blur_radius: 20.0,
        },
        snap: true,
    }
}

pub fn card_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_SURFACE.into()),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 14.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.008, 0.016, 0.043, 0.38),
            offset: Vector::new(0.0, 6.0),
            blur_radius: 16.0,
        },
        snap: true,
    }
}

pub fn hero_card_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(linear_grad(FRAC_PI_4, HERO_GRAD_START, HERO_GRAD_END)),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: Color::from_rgba(0.220, 0.741, 0.973, 0.30),
            width: 1.0,
            radius: 14.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.020, 0.055, 0.145, 0.40),
            offset: Vector::new(0.0, 4.0),
            blur_radius: 14.0,
        },
        snap: true,
    }
}

pub fn inset_well_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_INSET.into()),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_INSET,
            width: 1.0,
            radius: 10.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn item_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_ROW_ALT.into()),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 10.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn list_row_container(striped: bool) -> impl Fn(&Theme) -> container::Style {
    move |_theme: &Theme| container::Style {
        background: if striped {
            Some(Color::from_rgba(0.082, 0.125, 0.220, 0.32).into())
        } else {
            None
        },
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            radius: 8.0.into(),
            ..Default::default()
        },
        snap: true,
        ..Default::default()
    }
}

/// Multi-line alert / banner card with standard 12px rounded corners (never pill-distorted).
pub fn alert_card_container(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme: &Theme| container::Style {
        background: Some(Color { a: 0.12, ..color }.into()),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: Color { a: 0.38, ..color },
            width: 1.0,
            radius: 12.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

/// Compact single-line pill badge (radius 999).
pub fn badge_container(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme: &Theme| container::Style {
        background: Some(Color { a: 0.14, ..color }.into()),
        text_color: Some(color),
        border: Border {
            color: Color { a: 0.36, ..color },
            width: 1.0,
            radius: 999.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn neutral_pill_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_ELEVATED.into()),
        text_color: Some(TEXT_SECONDARY),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 999.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn count_chip_container(active: bool) -> impl Fn(&Theme) -> container::Style {
    move |_theme: &Theme| container::Style {
        background: Some(
            if active {
                Color {
                    a: 0.32,
                    ..ACCENT_BLUE
                }
            } else {
                Color::from_rgba(0.114, 0.173, 0.290, 0.55)
            }
            .into(),
        ),
        text_color: Some(if active {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        }),
        border: Border {
            radius: 999.0.into(),
            ..Default::default()
        },
        snap: true,
        ..Default::default()
    }
}

pub fn os_avatar_container(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme: &Theme| container::Style {
        background: Some(Color { a: 0.14, ..color }.into()),
        text_color: Some(color),
        border: Border {
            color: Color { a: 0.28, ..color },
            width: 1.0,
            radius: 10.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn status_dot_container(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme: &Theme| container::Style {
        background: Some(color.into()),
        border: Border {
            radius: 999.0.into(),
            ..Default::default()
        },
        shadow: Shadow {
            color: Color { a: 0.55, ..color },
            offset: Vector::new(0.0, 0.0),
            blur_radius: 6.0,
        },
        snap: true,
        ..Default::default()
    }
}

pub fn toolbar_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgba(0.043, 0.071, 0.133, 0.98).into()),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 0.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn toolbar_popover_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgba(0.047, 0.078, 0.149, 0.98).into()),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_STRONG,
            width: 1.0,
            radius: 12.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.60),
            offset: Vector::new(0.0, 10.0),
            blur_radius: 28.0,
        },
        snap: true,
    }
}

pub fn floating_pill_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgba(0.047, 0.078, 0.149, 0.95).into()),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: Color::from_rgba(0.220, 0.741, 0.973, 0.35),
            width: 1.0,
            radius: 12.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.55),
            offset: Vector::new(0.0, 8.0),
            blur_radius: 22.0,
        },
        snap: true,
    }
}

pub fn tooltip_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgb(0.071, 0.110, 0.196).into()),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_STRONG,
            width: 1.0,
            radius: 8.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
            offset: Vector::new(0.0, 4.0),
            blur_radius: 12.0,
        },
        snap: true,
    }
}

pub fn empty_icon_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_ELEVATED.into()),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 14.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn waiting_overlay_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgba(0.055, 0.086, 0.153, 0.92).into()),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_STRONG,
            width: 1.0,
            radius: 16.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.5),
            offset: Vector::new(0.0, 10.0),
            blur_radius: 28.0,
        },
        snap: true,
    }
}

// ============================================================================
// Button Styles
// ============================================================================

pub fn primary_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border_color, text_color) = match status {
        button::Status::Hovered => (
            linear_grad(
                FRAC_PI_4,
                Color::from_rgb(0.20, 0.46, 0.96),
                Color::from_rgb(0.32, 0.62, 1.0),
            ),
            Color::from_rgba(0.58, 0.78, 1.0, 0.55),
            Color::WHITE,
        ),
        button::Status::Pressed => (
            Background::Color(Color::from_rgb(0.12, 0.33, 0.80)),
            Color::from_rgba(0.38, 0.65, 0.98, 0.35),
            Color::WHITE,
        ),
        button::Status::Disabled => (
            Background::Color(Color::from_rgb(0.11, 0.16, 0.25)),
            BORDER_SUBTLE,
            TEXT_MUTED,
        ),
        button::Status::Active => (
            linear_grad(FRAC_PI_4, ACCENT_BLUE_DEEP, ACCENT_BLUE),
            Color::from_rgba(0.38, 0.65, 0.98, 0.42),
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
                color: Color::from_rgba(0.145, 0.388, 0.922, 0.28),
                offset: Vector::new(0.0, 3.0),
                blur_radius: 10.0,
            }
        },
        snap: true,
    }
}

pub fn secondary_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border_color) = match status {
        button::Status::Hovered => (Color::from_rgb(0.114, 0.173, 0.294), BORDER_STRONG),
        button::Status::Pressed => (Color::from_rgb(0.067, 0.102, 0.180), BORDER_SUBTLE),
        button::Status::Disabled => (BG_INSET, BORDER_INSET),
        button::Status::Active => (BG_ELEVATED, BORDER_SUBTLE),
    };
    button::Style {
        background: Some(bg.into()),
        text_color: if matches!(status, button::Status::Disabled) {
            TEXT_MUTED
        } else {
            TEXT_PRIMARY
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

pub fn ghost_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border_color, text_color) = match status {
        button::Status::Hovered => (
            Some(Color::from_rgba(0.169, 0.251, 0.408, 0.45).into()),
            BORDER_SUBTLE,
            TEXT_PRIMARY,
        ),
        button::Status::Pressed => (
            Some(Color::from_rgba(0.114, 0.173, 0.290, 0.55).into()),
            BORDER_SUBTLE,
            TEXT_PRIMARY,
        ),
        _ => (None, Color::TRANSPARENT, TEXT_SECONDARY),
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

pub fn success_soft_button(_theme: &Theme, status: button::Status) -> button::Style {
    let alpha = match status {
        button::Status::Hovered => 0.24,
        _ => 0.16,
    };
    button::Style {
        background: Some(Color { a: alpha, ..ACCENT_GREEN }.into()),
        text_color: ACCENT_GREEN,
        border: Border {
            color: Color { a: 0.45, ..ACCENT_GREEN },
            width: 1.0,
            radius: 8.0.into(),
        },
        snap: true,
        ..Default::default()
    }
}

pub fn danger_button(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => Color::from_rgb(0.97, 0.35, 0.35),
        button::Status::Pressed => Color::from_rgb(0.76, 0.18, 0.18),
        _ => Color::from_rgb(0.86, 0.22, 0.24),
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

pub fn danger_ghost_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border_color, text_color) = match status {
        button::Status::Hovered => (
            Color { a: 0.20, ..ACCENT_RED },
            Color { a: 0.55, ..ACCENT_RED },
            Color::from_rgb(0.99, 0.58, 0.58),
        ),
        button::Status::Pressed => (
            Color { a: 0.28, ..ACCENT_RED },
            Color { a: 0.65, ..ACCENT_RED },
            Color::WHITE,
        ),
        _ => (
            Color { a: 0.08, ..ACCENT_RED },
            Color { a: 0.28, ..ACCENT_RED },
            Color::from_rgb(0.97, 0.48, 0.48),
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
    move |_theme: &Theme, status: button::Status| {
        if active {
            button::Style {
                background: Some(
                    Color {
                        a: 0.20,
                        ..ACCENT_BLUE
                    }
                    .into(),
                ),
                text_color: TEXT_PRIMARY,
                border: Border {
                    color: Color {
                        a: 0.55,
                        ..ACCENT_BLUE_LIGHT
                    },
                    width: 1.0,
                    radius: 8.0.into(),
                },
                snap: true,
                ..Default::default()
            }
        } else {
            let (bg, text_color) = match status {
                button::Status::Hovered => (
                    Some(Color::from_rgba(0.114, 0.173, 0.290, 0.50).into()),
                    TEXT_PRIMARY,
                ),
                _ => (None, TEXT_SECONDARY),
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
    move |_theme: &Theme, status: button::Status| {
        if active {
            let alpha = if matches!(status, button::Status::Hovered) {
                0.28
            } else {
                0.20
            };
            button::Style {
                background: Some(
                    Color {
                        a: alpha,
                        ..ACCENT_BLUE
                    }
                    .into(),
                ),
                text_color: ACCENT_SKY,
                border: Border {
                    color: Color {
                        a: 0.52,
                        ..ACCENT_BLUE_LIGHT
                    },
                    width: 1.0,
                    radius: 7.0.into(),
                },
                snap: true,
                ..Default::default()
            }
        } else {
            let (bg, border_color, text_color) = match status {
                button::Status::Hovered => (
                    Color::from_rgb(0.118, 0.180, 0.306),
                    BORDER_STRONG,
                    TEXT_PRIMARY,
                ),
                button::Status::Pressed => (
                    Color::from_rgb(0.071, 0.110, 0.192),
                    BORDER_SUBTLE,
                    TEXT_PRIMARY,
                ),
                _ => (BG_ELEVATED, BORDER_SUBTLE, TEXT_PRIMARY),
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
    move |_theme: &Theme, status: button::Status| {
        let alpha = match status {
            button::Status::Hovered => 0.28,
            button::Status::Pressed => 0.34,
            _ => 0.18,
        };
        button::Style {
            background: Some(Color { a: alpha, ..accent }.into()),
            text_color: accent,
            border: Border {
                color: Color { a: 0.55, ..accent },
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
    move |_theme: &Theme, status: button::Status| {
        let alpha = if open {
            0.24
        } else {
            match status {
                button::Status::Hovered => 0.22,
                button::Status::Pressed => 0.28,
                _ => 0.14,
            }
        };
        let border_alpha = if open || matches!(status, button::Status::Hovered) {
            0.60
        } else {
            0.36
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
    move |_theme: &Theme, status: button::Status| {
        if active {
            let alpha = match status {
                button::Status::Hovered => 0.22,
                _ => 0.14,
            };
            button::Style {
                background: Some(Color { a: alpha, ..accent }.into()),
                text_color: TEXT_PRIMARY,
                border: Border {
                    color: Color { a: 0.52, ..accent },
                    width: 1.0,
                    radius: 9.0.into(),
                },
                snap: true,
                ..Default::default()
            }
        } else {
            let (bg, border) = match status {
                button::Status::Hovered => (Color::from_rgb(0.106, 0.161, 0.275), BORDER_STRONG),
                button::Status::Pressed => (Color::from_rgb(0.067, 0.102, 0.180), BORDER_SUBTLE),
                _ => (BG_ROW_ALT, BORDER_SUBTLE),
            };
            button::Style {
                background: Some(bg.into()),
                text_color: TEXT_PRIMARY,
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
    move |_theme: &Theme, status: button::Status| {
        if active {
            button::Style {
                background: Some(linear_grad(FRAC_PI_4, ACCENT_BLUE_DEEP, ACCENT_BLUE)),
                text_color: Color::WHITE,
                border: Border {
                    color: Color::from_rgba(0.376, 0.647, 0.980, 0.50),
                    width: 1.0,
                    radius: 7.0.into(),
                },
                snap: true,
                ..Default::default()
            }
        } else {
            let (bg, text_color) = match status {
                button::Status::Hovered => (Color::from_rgb(0.114, 0.173, 0.290), TEXT_PRIMARY),
                _ => (BG_ELEVATED, TEXT_SECONDARY),
            };
            button::Style {
                background: Some(bg.into()),
                text_color,
                border: Border {
                    color: BORDER_SUBTLE,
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
// Native Iced 0.14 Widget Styles (eliminating all raw Theme::Dark defaults)
// ============================================================================

pub fn text_input_style(_theme: &Theme, status: text_input::Status) -> text_input::Style {
    let (bg, border_color) = match status {
        text_input::Status::Focused { .. } => (Color::from_rgb(0.039, 0.067, 0.129), ACCENT_SKY),
        text_input::Status::Hovered => (BG_INSET, BORDER_STRONG),
        text_input::Status::Disabled => (Color::from_rgb(0.027, 0.043, 0.082), BORDER_INSET),
        text_input::Status::Active => (BG_INSET, BORDER_SUBTLE),
    };
    text_input::Style {
        background: bg.into(),
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 9.0.into(),
        },
        icon: TEXT_MUTED,
        placeholder: TEXT_MUTED,
        value: TEXT_PRIMARY,
        selection: Color {
            a: 0.35,
            ..ACCENT_BLUE
        },
    }
}

pub fn toggler_style(_theme: &Theme, status: toggler::Status) -> toggler::Style {
    let (is_toggled, is_hovered) = match status {
        toggler::Status::Active { is_toggled } => (is_toggled, false),
        toggler::Status::Hovered { is_toggled } => (is_toggled, true),
        toggler::Status::Disabled { is_toggled } => (is_toggled, false),
    };
    let background = if is_toggled {
        if is_hovered {
            ACCENT_BLUE_LIGHT.into()
        } else {
            linear_grad(FRAC_PI_4, ACCENT_BLUE_DEEP, ACCENT_BLUE)
        }
    } else if is_hovered {
        Color::from_rgb(0.145, 0.212, 0.345).into()
    } else {
        Color::from_rgb(0.106, 0.157, 0.263).into()
    };
    let bg_border = if is_toggled {
        Color::from_rgba(0.376, 0.647, 0.980, 0.55)
    } else {
        BORDER_STRONG
    };
    toggler::Style {
        background,
        background_border_width: 1.0,
        background_border_color: bg_border,
        foreground: if is_toggled {
            Color::WHITE.into()
        } else {
            Color::from_rgb(0.75, 0.81, 0.89).into()
        },
        foreground_border_width: 0.0,
        foreground_border_color: Color::TRANSPARENT,
        text_color: Some(TEXT_PRIMARY),
        border_radius: Some(999.0.into()),
        padding_ratio: 0.14,
    }
}

pub fn checkbox_style(_theme: &Theme, status: checkbox::Status) -> checkbox::Style {
    let (is_checked, is_hovered) = match status {
        checkbox::Status::Active { is_checked } => (is_checked, false),
        checkbox::Status::Hovered { is_checked } => (is_checked, true),
        checkbox::Status::Disabled { is_checked } => (is_checked, false),
    };
    checkbox::Style {
        background: if is_checked {
            if is_hovered {
                ACCENT_BLUE_LIGHT.into()
            } else {
                ACCENT_BLUE.into()
            }
        } else if is_hovered {
            BG_ELEVATED.into()
        } else {
            BG_INSET.into()
        },
        icon_color: Color::WHITE,
        border: Border {
            color: if is_checked {
                ACCENT_BLUE_LIGHT
            } else if is_hovered {
                BORDER_STRONG
            } else {
                BORDER_SUBTLE
            },
            width: 1.0,
            radius: 5.0.into(),
        },
        text_color: Some(TEXT_SECONDARY),
    }
}

pub fn slider_style(_theme: &Theme, status: slider::Status) -> slider::Style {
    let handle_color = match status {
        slider::Status::Hovered | slider::Status::Dragged => ACCENT_CYAN,
        slider::Status::Active => Color::WHITE,
    };
    slider::Style {
        rail: slider::Rail {
            backgrounds: (
                linear_grad(0.0, ACCENT_BLUE, ACCENT_CYAN),
                Color::from_rgb(0.114, 0.173, 0.290).into(),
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
            border_color: ACCENT_BLUE_DEEP,
        },
    }
}

pub fn progress_bar_style(accent: Color) -> impl Fn(&Theme) -> progress_bar::Style {
    move |_theme: &Theme| progress_bar::Style {
        background: Color::from_rgb(0.075, 0.118, 0.200).into(),
        bar: accent.into(),
        border: Border {
            color: Color::from_rgba(0.169, 0.251, 0.408, 0.45),
            width: 0.5,
            radius: 999.0.into(),
        },
    }
}

pub fn scrollable_style(_theme: &Theme, status: scrollable::Status) -> scrollable::Style {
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
                Color::from_rgba(0.376, 0.647, 0.980, 0.55).into()
            } else {
                Color::from_rgba(0.231, 0.345, 0.545, 0.32).into()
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
            background: BG_ELEVATED.into(),
            border: Border {
                color: BORDER_STRONG,
                width: 1.0,
                radius: 999.0.into(),
            },
            shadow: Shadow::default(),
            icon: TEXT_PRIMARY,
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

pub fn rule_style(_theme: &Theme) -> rule::Style {
    rule::Style {
        color: BORDER_SUBTLE,
        radius: 0.0.into(),
        fill_mode: rule::FillMode::Full,
        snap: true,
    }
}

pub fn toolbar_divider_style(_theme: &Theme) -> rule::Style {
    rule::Style {
        color: Color::from_rgba(0.169, 0.251, 0.408, 0.70),
        radius: 0.0.into(),
        fill_mode: rule::FillMode::Padded(4),
        snap: true,
    }
}
