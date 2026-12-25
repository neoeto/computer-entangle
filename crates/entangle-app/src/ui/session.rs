use entangle_proto::{KeyMapMode, SpecialCombo};
use iced::widget::{Row, Space, button, column, container, row, shader, slider, text};
use iced::{Alignment, Element, Length, window};

use crate::app::SessionWindowState;
use crate::message::Message;
use crate::renderer::VideoCanvasProgram;
use crate::ui::theme;

pub fn view_session<'a>(
    window_id: window::Id,
    state: &'a SessionWindowState,
) -> Element<'a, Message> {
    let displays = state.handle.displays();
    let telemetry = state.handle.telemetry();

    let mut top_bar_items = Row::new().spacing(8).align_y(Alignment::Center);

    // Monitor buttons
    for (idx, disp) in displays.iter().enumerate() {
        let is_selected = disp.id == state.active_display_id;
        let label = format!("屏{}", idx + 1);
        let style = if is_selected {
            theme::active_tab_button
        } else {
            theme::secondary_button
        };
        top_bar_items = top_bar_items.push(
            button(text(label).size(12))
                .padding([5, 10])
                .style(style)
                .on_press(Message::SessionSelectDisplay(window_id, disp.id)),
        );
    }

    // Quality preset button
    top_bar_items = top_bar_items.push(
        button(text(format!("画质: {}", state.quality.label())).size(12))
            .padding([5, 10])
            .style(theme::secondary_button)
            .on_press(Message::SessionCycleQuality(window_id)),
    );

    // Fit / Stretch
    top_bar_items = top_bar_items.push(
        button(text(if state.stretch_fill { "铺满" } else { "等比" }).size(12))
            .padding([5, 10])
            .style(theme::secondary_button)
            .on_press(Message::SessionToggleStretch(window_id)),
    );

    // Fullscreen
    top_bar_items = top_bar_items.push(
        button(text(if state.fullscreen { "退出全屏" } else { "全屏" }).size(12))
            .padding([5, 10])
            .style(theme::secondary_button)
            .on_press(Message::SessionToggleFullscreen(window_id)),
    );

    // Audio mute & volume
    top_bar_items = top_bar_items.push(
        button(text(if state.audio_muted { "静音" } else { "声音" }).size(12))
            .padding([5, 10])
            .style(if state.audio_muted {
                theme::secondary_button
            } else {
                theme::active_tab_button
            })
            .on_press(Message::SessionToggleAudioMute(window_id)),
    );
    top_bar_items = top_bar_items.push(
        slider(0.0..=1.2, state.audio_volume, move |v| {
            Message::SessionAudioVolume(window_id, v)
        })
        .step(0.05_f32)
        .width(Length::Fixed(70.0)),
    );

    // Clipboard sync toggle
    top_bar_items = top_bar_items.push(
        button(text("剪贴板").size(12))
            .padding([5, 10])
            .style(if state.clipboard_enabled {
                theme::active_tab_button
            } else {
                theme::secondary_button
            })
            .on_press(Message::SessionToggleClipboard(window_id)),
    );

    // Smart cross-OS keymap toggle
    let km_label = match state.keymap_mode {
        KeyMapMode::SmartCrossOs => "键位: 智能",
        KeyMapMode::Raw => "键位: 原样",
    };
    top_bar_items = top_bar_items.push(
        button(text(km_label).size(12))
            .padding([5, 10])
            .style(theme::secondary_button)
            .on_press(Message::SessionToggleKeyMapMode(window_id)),
    );

    // Special shortcuts
    top_bar_items = top_bar_items.push(
        button(text("Ctrl+Alt+Del").size(11))
            .padding([5, 8])
            .style(theme::secondary_button)
            .on_press(Message::SessionSendSpecial(
                window_id,
                SpecialCombo::CtrlAltDelete,
            )),
    );
    top_bar_items = top_bar_items.push(
        button(text("锁屏").size(11))
            .padding([5, 8])
            .style(theme::secondary_button)
            .on_press(Message::SessionSendSpecial(
                window_id,
                SpecialCombo::LockScreen,
            )),
    );

    // File manager launcher
    top_bar_items = top_bar_items.push(
        button(text("文件传输").size(12))
            .padding([5, 10])
            .style(theme::primary_button)
            .on_press(Message::SessionOpenFileManager(window_id)),
    );

    top_bar_items = top_bar_items.push(Space::new().width(Length::Fill));

    // Telemetry pill
    let route_label = telemetry
        .route
        .map(|r| r.label())
        .unwrap_or("连接中");
    let codec_str = if telemetry.codec_label.is_empty() {
        "..."
    } else {
        telemetry.codec_label.as_str()
    };
    let stats_text = format!(
        "{route_label} · {:.1}ms · {:.0} FPS · {:.1} Mbps · {codec_str}",
        telemetry.rtt_ms, telemetry.fps, telemetry.rx_mbps
    );
    top_bar_items = top_bar_items.push(
        container(text(stats_text).size(11))
            .padding([4, 10])
            .style(theme::badge_container(theme::ACCENT_GREEN)),
    );

    top_bar_items = top_bar_items.push(
        button(text("收起").size(11))
            .padding([5, 8])
            .style(theme::secondary_button)
            .on_press(Message::SessionToggleToolbar(window_id)),
    );

    top_bar_items = top_bar_items.push(
        button(text("断开").size(12))
            .padding([5, 12])
            .style(theme::danger_button)
            .on_press(Message::SessionDisconnect(window_id)),
    );

    let canvas = shader(VideoCanvasProgram {
        window_id,
        session_key: state.session_key,
        display_id: state.active_display_id,
        frame: state.handle.latest_frame(),
        stretch_fill: state.stretch_fill,
    })
    .width(Length::Fill)
    .height(Length::Fill);

    let layout = if state.toolbar_visible {
        column![
            container(top_bar_items)
                .padding([8, 12])
                .width(Length::Fill)
                .style(theme::toolbar_container),
            canvas,
        ]
    } else {
        let mini_bar = container(
            row![
                text(format!("已连接: {}", state.handle.host_name))
                    .size(11)
                    .color(theme::TEXT_MUTED),
                Space::new().width(Length::Fill),
                button(text("展开工具栏").size(11))
                    .padding([3, 10])
                    .style(theme::secondary_button)
                    .on_press(Message::SessionToggleToolbar(window_id)),
            ]
            .align_y(Alignment::Center),
        )
        .padding([4, 10])
        .width(Length::Fill)
        .style(theme::toolbar_container);
        column![mini_bar, canvas]
    };

    container(layout)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::root_container)
        .into()
}
