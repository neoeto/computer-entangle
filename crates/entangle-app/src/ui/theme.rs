use iced::widget::{button, container};
use iced::{Border, Color, Shadow, Theme, Vector};

pub const BG_ROOT: Color = Color::from_rgb(0.055, 0.067, 0.090); // #0E1117
pub const BG_SURFACE: Color = Color::from_rgb(0.086, 0.106, 0.137); // #161B23
pub const BG_ELEVATED: Color = Color::from_rgb(0.118, 0.145, 0.188); // #1E2530
pub const BORDER_SUBTLE: Color = Color::from_rgb(0.180, 0.212, 0.263); // #2E3643
pub const TEXT_PRIMARY: Color = Color::from_rgb(0.925, 0.945, 0.976);
pub const TEXT_MUTED: Color = Color::from_rgb(0.569, 0.624, 0.706);
pub const ACCENT_BLUE: Color = Color::from_rgb(0.231, 0.510, 0.965); // #3B82F6
pub const ACCENT_GREEN: Color = Color::from_rgb(0.133, 0.773, 0.369); // #22C55E
pub const ACCENT_AMBER: Color = Color::from_rgb(0.961, 0.620, 0.043); // #F59E0B
pub const ACCENT_RED: Color = Color::from_rgb(0.937, 0.267, 0.267); // #EF4444

pub fn root_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_ROOT.into()),
        text_color: Some(TEXT_PRIMARY),
        ..Default::default()
    }
}

pub fn card_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_SURFACE.into()),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 12.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.25),
            offset: Vector::new(0.0, 4.0),
            blur_radius: 12.0,
        },
        snap: true,
    }
}

pub fn item_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_ELEVATED.into()),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 8.0.into(),
        },
        ..Default::default()
    }
}

pub fn toolbar_container(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgba(0.075, 0.090, 0.120, 0.96).into()),
        text_color: Some(TEXT_PRIMARY),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

pub fn badge_container(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme: &Theme| container::Style {
        background: Some(Color { a: 0.18, ..color }.into()),
        text_color: Some(color),
        border: Border {
            color: Color { a: 0.45, ..color },
            width: 1.0,
            radius: 999.0.into(),
        },
        ..Default::default()
    }
}

pub fn primary_button(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => Color::from_rgb(0.30, 0.57, 0.99),
        button::Status::Pressed => Color::from_rgb(0.18, 0.43, 0.86),
        button::Status::Disabled => Color::from_rgb(0.20, 0.25, 0.34),
        button::Status::Active => ACCENT_BLUE,
    };
    button::Style {
        background: Some(bg.into()),
        text_color: Color::WHITE,
        border: Border {
            radius: 8.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

pub fn danger_button(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => Color::from_rgb(0.97, 0.35, 0.35),
        button::Status::Pressed => Color::from_rgb(0.78, 0.20, 0.20),
        _ => ACCENT_RED,
    };
    button::Style {
        background: Some(bg.into()),
        text_color: Color::WHITE,
        border: Border {
            radius: 8.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

pub fn secondary_button(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => Color::from_rgb(0.17, 0.21, 0.27),
        button::Status::Pressed => Color::from_rgb(0.12, 0.15, 0.20),
        _ => BG_ELEVATED,
    };
    button::Style {
        background: Some(bg.into()),
        text_color: TEXT_PRIMARY,
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 8.0.into(),
        },
        ..Default::default()
    }
}

pub fn active_tab_button(_theme: &Theme, _status: button::Status) -> button::Style {
    button::Style {
        background: Some(Color { a: 0.22, ..ACCENT_BLUE }.into()),
        text_color: Color::from_rgb(0.55, 0.76, 1.0),
        border: Border {
            color: ACCENT_BLUE,
            width: 1.0,
            radius: 8.0.into(),
        },
        ..Default::default()
    }
}
