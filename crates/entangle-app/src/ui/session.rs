use entangle_proto::{KeyMapMode, SpecialCombo};
use iced::widget::text::Wrapping;
use iced::widget::tooltip::Position;
use iced::widget::{
    Row, Space, button, column, container, row, rule, shader, slider, stack, text, tooltip,
};
use iced::{Alignment, Color, Element, Length, window};

use crate::app::SessionWindowState;
use crate::message::Message;
use crate::renderer::VideoCanvasProgram;
use crate::ui::{icons, theme};

pub fn view_session<'a>(
    window_id: window::Id,
    state: &'a SessionWindowState,
) -> Element<'a, Message> {
    let displays = state.handle.displays();
    let telemetry = state.handle.telemetry();
    let frame = state.handle.latest_frame();
    let has_frame = frame.is_some();

    let route_label = telemetry.route.map(|r| r.label()).unwrap_or("连接中");
    let route_short = match telemetry.route {
        Some(entangle_transport::TransportRouteKind::LanDirect) => "LAN",
        Some(entangle_transport::TransportRouteKind::WanP2pDirect) => "P2P",
        Some(entangle_transport::TransportRouteKind::WanRelayed) => "中继",
        None => "连接中",
    };
    let codec_short = compact_codec_label(&telemetry.codec_label, telemetry.is_hardware);
    let stats_color = telemetry_color(telemetry.rtt_ms, telemetry.fps);
    let ascii_metrics = format!(
        "{:.1}ms · {:.0}fps · {:.1}M · {codec_short}",
        telemetry.rtt_ms, telemetry.fps, telemetry.rx_mbps
    );

    let canvas: Element<'a, Message> = shader(VideoCanvasProgram {
        window_id,
        session_key: state.session_key,
        display_id: state.active_display_id,
        frame,
        stretch_fill: state.stretch_fill,
    })
    .width(Length::Fill)
    .height(Length::Fill)
    .into();

    let canvas_area: Element<'a, Message> = if has_frame {
        canvas
    } else {
        let waiting_card = container(
            column![
                container(icons::icon(icons::VIDEO, 24.0, theme::ACCENT_SKY))
                    .width(Length::Fixed(52.0))
                    .height(Length::Fixed(52.0))
                    .center_x(Length::Fill)
                    .center_y(Length::Fill)
                    .style(theme::empty_icon_container),
                text("正在同步远端画面...")
                    .size(15)
                    .font(theme::FONT_SEMIBOLD)
                    .color(theme::TEXT_PRIMARY),
                text(format!(
                    "{} ({}) · {}",
                    state.handle.host_name, state.handle.host_device_id, route_label
                ))
                .size(12)
                .color(theme::TEXT_SECONDARY),
            ]
            .spacing(10)
            .align_x(Alignment::Center),
        )
        .padding([24, 32])
        .style(theme::waiting_overlay_container);

        let waiting_layer = container(waiting_card)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill);

        stack![canvas, waiting_layer].into()
    };

    if state.toolbar_visible {
        let mut bar = Row::new().spacing(5).align_y(Alignment::Center);

        // Group 1: Display selector
        if !displays.is_empty() {
            for (idx, disp) in displays.iter().enumerate() {
                let is_selected = disp.id == state.active_display_id;
                bar = bar.push(
                    button(
                        text(format!("屏{}", idx + 1))
                            .size(12)
                            .wrapping(Wrapping::None)
                            .font(if is_selected {
                                theme::FONT_SEMIBOLD
                            } else {
                                theme::FONT_MEDIUM
                            }),
                    )
                    .padding([5, 8])
                    .style(theme::toolbar_button(is_selected))
                    .on_press(Message::SessionSelectDisplay(window_id, disp.id)),
                );
            }
            bar = bar.push(toolbar_sep());
        }

        // Group 2: Video quality & viewport fit / fullscreen
        bar = bar.push(with_tooltip(
            button(
                row![
                    icons::icon(icons::SLIDERS, 13.0, theme::TEXT_SECONDARY),
                    text(state.quality.label())
                        .size(12)
                        .wrapping(Wrapping::None),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([5, 8])
            .style(theme::toolbar_button(false))
            .on_press(Message::SessionCycleQuality(window_id)),
            "切换画质与码率档位（自动 / 超清 / 均衡 / 低延迟）",
        ));

        bar = bar.push(with_tooltip(
            button(
                row![
                    icons::icon(
                        icons::FIT_SCREEN,
                        13.0,
                        if state.stretch_fill {
                            theme::ACCENT_SKY
                        } else {
                            theme::TEXT_SECONDARY
                        }
                    ),
                    text(if state.stretch_fill { "铺满" } else { "等比" })
                        .size(12)
                        .wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 8])
            .style(theme::toolbar_button(state.stretch_fill))
            .on_press(Message::SessionToggleStretch(window_id)),
            "切换保持比例 / 拉伸铺满",
        ));

        bar = bar.push(with_tooltip(
            button(icons::icon(
                if state.fullscreen {
                    icons::MINIMIZE
                } else {
                    icons::MAXIMIZE
                },
                14.0,
                if state.fullscreen {
                    theme::ACCENT_SKY
                } else {
                    theme::TEXT_PRIMARY
                },
            ))
            .padding([5, 7])
            .style(theme::toolbar_button(state.fullscreen))
            .on_press(Message::SessionToggleFullscreen(window_id)),
            if state.fullscreen {
                "退出全屏"
            } else {
                "进入全屏"
            },
        ));

        bar = bar.push(toolbar_sep());

        // Group 3: Audio, Clipboard, Keymap, Special Shortcuts
        bar = bar.push(with_tooltip(
            button(icons::icon(
                if state.audio_muted {
                    icons::VOLUME_OFF
                } else {
                    icons::VOLUME_ON
                },
                14.0,
                if state.audio_muted {
                    theme::TEXT_MUTED
                } else {
                    theme::ACCENT_SKY
                },
            ))
            .padding([5, 7])
            .style(theme::toolbar_button(!state.audio_muted))
            .on_press(Message::SessionToggleAudioMute(window_id)),
            if state.audio_muted {
                "取消静音"
            } else {
                "静音远程声音"
            },
        ));

        bar = bar.push(
            slider(0.0..=1.2, state.audio_volume, move |v| {
                Message::SessionAudioVolume(window_id, v)
            })
            .step(0.05_f32)
            .width(Length::Fixed(56.0))
            .style(theme::slider_style),
        );

        bar = bar.push(with_tooltip(
            button(
                row![
                    icons::icon(
                        icons::CLIPBOARD,
                        13.0,
                        if state.clipboard_enabled {
                            theme::ACCENT_SKY
                        } else {
                            theme::TEXT_SECONDARY
                        }
                    ),
                    text("剪贴板").size(12).wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 8])
            .style(theme::toolbar_button(state.clipboard_enabled))
            .on_press(Message::SessionToggleClipboard(window_id)),
            "开启/关闭双向剪贴板同步",
        ));

        let is_smart_km = matches!(state.keymap_mode, KeyMapMode::SmartCrossOs);
        bar = bar.push(with_tooltip(
            button(
                row![
                    icons::icon(
                        icons::KEYBOARD,
                        13.0,
                        if is_smart_km {
                            theme::ACCENT_SKY
                        } else {
                            theme::TEXT_SECONDARY
                        }
                    ),
                    text(if is_smart_km { "智能" } else { "原样" })
                        .size(12)
                        .wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 8])
            .style(theme::toolbar_button(is_smart_km))
            .on_press(Message::SessionToggleKeyMapMode(window_id)),
            "键位模式：智能跨系统互转 Cmd ↔ Ctrl / 原样透传",
        ));

        bar = bar.push(with_tooltip(
            button(
                text("Ctrl+Alt+Del")
                    .size(11)
                    .font(theme::FONT_MONO)
                    .wrapping(Wrapping::None),
            )
            .padding([5, 7])
            .style(theme::toolbar_button(false))
            .on_press(Message::SessionSendSpecial(
                window_id,
                SpecialCombo::CtrlAltDelete,
            )),
            "向远端发送 Ctrl+Alt+Del",
        ));

        bar = bar.push(with_tooltip(
            button(
                row![
                    icons::icon(icons::LOCK, 12.5, theme::TEXT_SECONDARY),
                    text("锁屏").size(11.5).wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 7])
            .style(theme::toolbar_button(false))
            .on_press(Message::SessionSendSpecial(
                window_id,
                SpecialCombo::LockScreen,
            )),
            "锁定远端电脑屏幕",
        ));

        bar = bar.push(toolbar_sep());

        // Group 4: File Transfer, Telemetry Pill, Collapse, Disconnect
        bar = bar.push(with_tooltip(
            button(
                row![
                    icons::icon(icons::FOLDER, 13.5, Color::WHITE),
                    text("文件")
                        .size(12)
                        .font(theme::FONT_MEDIUM)
                        .wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 9])
            .style(theme::primary_button)
            .on_press(Message::SessionOpenFileManager(window_id)),
            "打开双栏文件传输管理器",
        ));

        bar = bar.push(Space::new().width(Length::Fill));

        // Keep CJK route label in default sans font and pure ASCII metrics in monospace
        // so cosmic-text never triggers CJK fallback line-box inflation on macOS.
        let telemetry_pill = container(
            row![
                status_dot(stats_color, 6.0),
                text(route_short)
                    .size(11)
                    .font(theme::FONT_SEMIBOLD)
                    .wrapping(Wrapping::None),
                text("·").size(11).wrapping(Wrapping::None),
                text(ascii_metrics)
                    .size(11)
                    .font(theme::FONT_MONO)
                    .wrapping(Wrapping::None),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        )
        .padding([4, 9])
        .style(theme::badge_container(stats_color));

        bar = bar.push(with_tooltip(
            telemetry_pill,
            "实时链路遥测（路由 · 往返延迟 · 帧率 · 码率 · 解码器）",
        ));

        bar = bar.push(with_tooltip(
            button(icons::icon(icons::CHEVRON_UP, 14.0, theme::TEXT_SECONDARY))
                .padding([5, 7])
                .style(theme::toolbar_button(false))
                .on_press(Message::SessionToggleToolbar(window_id)),
            "收起工具栏（顶部悬浮胶囊模式）",
        ));

        bar = bar.push(
            button(
                text("断开")
                    .size(12)
                    .font(theme::FONT_SEMIBOLD)
                    .wrapping(Wrapping::None),
            )
            .padding([5, 10])
            .style(theme::danger_button)
            .on_press(Message::SessionDisconnect(window_id)),
        );

        container(column![
            container(bar)
                .padding([6, 10])
                .width(Length::Fill)
                .style(theme::toolbar_container),
            canvas_area,
        ])
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::root_container)
        .into()
    } else {
        // Collapsed state: 100% full-height canvas with a compact centered floating glass pill
        let compact_stats = format!("{:.1}ms · {:.0} FPS", telemetry.rtt_ms, telemetry.fps);
        let floating_pill = container(
            row![
                status_dot(stats_color, 7.0),
                text(&state.handle.host_name)
                    .size(12)
                    .font(theme::FONT_SEMIBOLD)
                    .color(theme::TEXT_PRIMARY)
                    .wrapping(Wrapping::None),
                text("·").size(12).color(theme::TEXT_MUTED),
                text(compact_stats)
                    .size(11.5)
                    .font(theme::FONT_MONO)
                    .color(theme::TEXT_SECONDARY)
                    .wrapping(Wrapping::None),
                button(
                    row![
                        icons::icon(icons::CHEVRON_DOWN, 13.0, theme::TEXT_PRIMARY),
                        text("展开")
                            .size(11.5)
                            .font(theme::FONT_MEDIUM)
                            .wrapping(Wrapping::None),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([3, 9])
                .style(theme::secondary_button)
                .on_press(Message::SessionToggleToolbar(window_id)),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([6, 12])
        .style(theme::floating_pill_container);

        let overlay = container(floating_pill)
            .width(Length::Fill)
            .padding([10, 0])
            .center_x(Length::Fill);

        container(stack![canvas_area, overlay])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::root_container)
            .into()
    }
}

fn compact_codec_label(raw: &str, is_hardware: bool) -> String {
    if raw.is_empty() {
        return "...".into();
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("videotoolbox") {
        if lower.contains("265") || lower.contains("hevc") {
            "H265 HW".into()
        } else {
            "H264 HW".into()
        }
    } else if lower.contains("openh264") {
        "H264 SW".into()
    } else if lower.contains("raw") {
        "RAW".into()
    } else if is_hardware {
        format!("{raw} HW")
    } else {
        raw.to_string()
    }
}

fn toolbar_sep<'a>() -> Element<'a, Message> {
    container(rule::vertical(1).style(theme::toolbar_divider_style))
        .height(Length::Fixed(18.0))
        .into()
}

fn with_tooltip<'a>(
    content: impl Into<Element<'a, Message>>,
    tip: &'static str,
) -> Element<'a, Message> {
    tooltip(
        content,
        container(text(tip).size(11.5).color(theme::TEXT_PRIMARY))
            .padding([5, 9])
            .style(theme::tooltip_container),
        Position::Bottom,
    )
    .gap(6)
    .into()
}

fn status_dot<'a>(color: Color, size: f32) -> Element<'a, Message> {
    container(Space::new())
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(theme::status_dot_container(color))
        .into()
}

fn telemetry_color(rtt_ms: f32, fps: f32) -> Color {
    if fps <= 0.1 && rtt_ms <= 0.1 {
        theme::ACCENT_SKY
    } else if rtt_ms < 30.0 {
        theme::ACCENT_GREEN
    } else if rtt_ms < 80.0 {
        theme::ACCENT_SKY
    } else if rtt_ms < 150.0 {
        theme::ACCENT_AMBER
    } else {
        theme::ACCENT_RED
    }
}
