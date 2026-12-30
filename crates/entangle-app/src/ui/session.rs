use entangle_core::SystemSasFeedback;
use entangle_proto::{
    ChromaMode, ConsoleSessionPhase, DisplayInfo, KeyMapMode, OsKind, QualityPreset,
    ResolutionAdaptMode, SpecialCombo, SystemSasAvailability, SystemSasOutcome,
};
use iced::widget::text::Wrapping;
use iced::widget::tooltip::Position;
use iced::widget::{
    Column, Row, Space, button, column, container, mouse_area, row, rule, scrollable, shader,
    slider, stack, text, tooltip,
};
use iced::{Alignment, Color, Element, Length, Padding, mouse, window};

use crate::app::SessionWindowState;
use crate::message::{Message, SessionToolbarMenu};
use crate::native_gestures::SideButtonMode;
use crate::renderer::VideoCanvasProgram;
use crate::renderer::ime::ImeCanvas;
use crate::renderer::pipeline::ViewScaleMode;
use crate::ui::icons;
use crate::ui::support::{
    SessionChatState, view_annotation_bar, view_controller_chat_panel, view_incoming_chat_toast,
};
use crate::ui::theme::{self, UiPalette};

pub fn view_session<'a>(
    window_id: window::Id,
    state: &'a SessionWindowState,
    chat: Option<&'a SessionChatState>,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let console_status = state.handle.console_status();
    let sys_service = state.handle.is_system_service_only();
    let sys_streaming = console_status
        .as_ref()
        .is_some_and(|s| s.desktop_streaming);

    if sys_service && !sys_streaming {
        let telemetry = state.handle.telemetry();
        let route_label = telemetry.route.map(|r| r.label()).unwrap_or("连接中");
        let (title_text, subtitle_text) = if !state.handle.is_connected() {
            (
                "系统服务连接已断开",
                "连接已终止，可重试或断开窗口。".to_string(),
            )
        } else if let Some(cs) = &console_status {
            let title = match cs.phase {
                ConsoleSessionPhase::PreLogin => "等待操作系统登录",
                ConsoleSessionPhase::Locked => "被控机屏幕已锁定",
                ConsoleSessionPhase::SecureDesktopUac => "Windows UAC 安全桌面受保护",
                ConsoleSessionPhase::Transitioning => "正在切换物理控制台会话",
                ConsoleSessionPhase::NoActiveConsole => "正在等待活跃物理控制台",
                ConsoleSessionPhase::Unlocked => "正在恢复控制台桌面串流…",
            };
            let sub = cs.detail.clone().unwrap_or_else(|| {
                "在本机完成登录或解锁后，此窗口将自动衔接至同一物理控制台的桌面串流。".into()
            });
            (title, sub)
        } else {
            (
                "系统服务已连接",
                "正在同步被控机控制台状态；登录或解锁后将自动恢复桌面串流。".to_string(),
            )
        };

        let mut content = column![
            container(
                row![
                    status_dot(
                        if state.handle.is_connected() {
                            p.accent_green
                        } else {
                            p.accent_amber
                        },
                        7.0,
                    ),
                    text(format!(
                        "{} · {} · {:.0}ms",
                        state.handle.host_name, route_label, telemetry.rtt_ms
                    ))
                    .size(11.5)
                    .font(theme::FONT_MONO)
                    .color(p.text_secondary),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([5, 11])
            .style(theme::neutral_pill_container),
            text(title_text)
                .size(21)
                .font(theme::FONT_SEMIBOLD)
                .color(p.text_primary),
            text(subtitle_text)
                .size(13)
                .color(p.text_secondary),
        ]
        .spacing(12)
        .max_width(520.0)
        .align_x(Alignment::Center);
        if state.handle.is_connected()
            && state.handle.host_os == OsKind::Windows
            && let Some(sas) = state.handle.system_sas_status()
        {
            let mut send_sas =
                button(text("发送 Ctrl+Alt+Del").size(13)).style(theme::primary_button);
            if sas.availability == Some(SystemSasAvailability::Available)
                && sas.feedback != SystemSasFeedback::Pending
            {
                send_sas = send_sas.on_press(Message::SessionSendSpecial(
                    window_id,
                    SpecialCombo::CtrlAltDelete,
                ));
            }
            content = content.push(send_sas);

            let detail = match sas.availability {
                None => Some("正在检查 Windows 安全注意序列策略。"),
                Some(SystemSasAvailability::PolicyBlocked) => {
                    Some("Windows 策略未允许服务发送 Ctrl+Alt+Del。")
                }
                Some(SystemSasAvailability::NoActiveConsole) => {
                    Some("正在等待被控机的物理控制台。")
                }
                Some(SystemSasAvailability::Unavailable) => {
                    Some("当前系统服务的 Ctrl+Alt+Del 不可用。")
                }
                Some(SystemSasAvailability::Available) => None,
            };
            if let Some(detail) = detail {
                content = content.push(text(detail).size(12).color(p.text_secondary));
            }
            let feedback = match sas.feedback {
                SystemSasFeedback::Pending => Some("正在发送请求……"),
                SystemSasFeedback::Reply(SystemSasOutcome::Requested) => {
                    Some("已向 Windows 请求 Ctrl+Alt+Del。")
                }
                SystemSasFeedback::Reply(SystemSasOutcome::RateLimited) => {
                    Some("请求过于频繁，请稍后重试。")
                }
                SystemSasFeedback::TimedOut => Some("等待系统服务回执超时。"),
                _ => None,
            };
            if let Some(feedback) = feedback {
                content = content.push(text(feedback).size(12).color(p.text_secondary));
            }
        }
        if let Some(reconnect) = &state.reconnect {
            let status = reconnect
                .last_error
                .as_deref()
                .unwrap_or("正在等待自动重连");
            content = content.push(text(status).size(12).color(p.text_secondary));
        }
        return container(
            content.push(
                button(text("断开").size(13))
                    .padding([7, 18])
                    .style(theme::secondary_button)
                    .on_press(Message::SessionDisconnect(window_id)),
            ),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(theme::root_container)
        .into();
    }

    let displays = state.handle.displays();
    let granted = state.handle.granted_permissions();
    let effective_view_only = state.view_only || !granted.allow_input;
    let telemetry = state.handle.telemetry();
    let frame = state.handle.latest_frame_for_display(state.active_display_id);
    let has_frame = frame.is_some();

    let route_label = telemetry.route.map(|r| r.label()).unwrap_or("连接中");
    let route_short = match telemetry.route {
        Some(entangle_transport::TransportRouteKind::LanDirect) => "LAN",
        Some(entangle_transport::TransportRouteKind::WanP2pDirect) => "P2P",
        Some(entangle_transport::TransportRouteKind::WanRelayed) => "中继",
        None => "连接中",
    };
    let codec_short = compact_codec_label(&telemetry.codec_label, telemetry.is_hardware);
    let stats_color = telemetry_color(telemetry.rtt_ms, telemetry.fps, p);
    let res_prefix = if telemetry.frame_width > 0 && telemetry.frame_height > 0 {
        format!("{}x{} · ", telemetry.frame_width, telemetry.frame_height)
    } else {
        String::new()
    };
    let chroma_suffix = if telemetry.chroma_444 { "·444" } else { "" };
    let ascii_metrics_full = format!(
        "{res_prefix}{:.1}ms · {:.0}fps · {:.1}M · {codec_short}{chroma_suffix}",
        telemetry.rtt_ms, telemetry.fps, telemetry.rx_mbps
    );
    let ascii_metrics_mid = format!(
        "{:.1}ms · {:.0}fps · {:.1}M",
        telemetry.rtt_ms, telemetry.fps, telemetry.rx_mbps
    );
    let ascii_metrics_compact = format!("{:.0}ms · {:.0}fps", telemetry.rtt_ms, telemetry.fps);
    let ascii_metrics_tiny = format!("{:.0}ms · {:.0}", telemetry.rtt_ms, telemetry.fps);

    let active_menu = if state.toolbar_visible && state.reconnect.is_none() {
        state.open_toolbar_menu
    } else {
        None
    };
    let menu_open = active_menu.is_some();
    let terminal_focused = state
        .terminal_drawer
        .as_ref()
        .is_some_and(|panel| panel.focused);

    let canvas: Element<'a, Message> = shader(VideoCanvasProgram {
        window_id,
        session_key: state.session_key,
        display_id: state.active_display_id,
        frame,
        annotation_frame: state.annotation_overlay_cache.clone(),
        annotation_mode: state.annotation_mode && !menu_open,
        chat_focused: state.chat_open && state.chat_focused,
        scale_mode: state.scale_mode,
        pan: state.pan,
        scale_factor: state.scale_factor,
        sharpen_enabled: state.sharpen_enabled,
        remote_cursor: state.handle.remote_cursor(),
        view_only: effective_view_only || menu_open,
        trackpad_gestures: state.trackpad_gestures,
        side_button_mode: state.side_button_mode,
        native_canvas_slot: state.native_canvas_slot.clone(),
    })
    .width(Length::Fill)
    .height(Length::Fill)
    .into();

    let canvas_core: Element<'a, Message> = if let Some(rc) = &state.reconnect {
        let now = std::time::Instant::now();
        let status_line = if rc.in_flight {
            format!("正在尝试第 {} 次自动重连...", rc.attempt)
        } else {
            let secs = rc.next_retry_at.saturating_duration_since(now).as_secs().max(1);
            format!(
                "网络连接中断，将在 {} 秒后进行第 {} 次重连...",
                secs,
                rc.attempt + 1
            )
        };
        let mut rc_col = column![
            container(icons::icon(icons::REFRESH, 22.0, p.accent_amber))
                .width(Length::Fixed(50.0))
                .height(Length::Fixed(50.0))
                .center_x(Length::Fill)
                .center_y(Length::Fill)
                .style(theme::empty_icon_container),
            text("连接已断开 · 自动恢复中")
                .size(15)
                .font(theme::FONT_SEMIBOLD)
                .color(p.text_primary),
            text(status_line)
                .size(12.5)
                .color(p.text_secondary),
        ]
        .spacing(10)
        .align_x(Alignment::Center);

        if let Some(err) = &rc.last_error {
            rc_col = rc_col.push(text(err).size(11.5).color(p.text_error));
        }

        let mut retry_btn = button(
            row![
                icons::icon(icons::REFRESH, 13.0, Color::WHITE),
                text(if rc.in_flight { "重连中..." } else { "立即重试" })
                    .size(12.5)
                    .font(theme::FONT_MEDIUM),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        )
        .padding([7, 16])
        .style(theme::primary_button);
        if !rc.in_flight {
            retry_btn = retry_btn.on_press(Message::SessionReconnectNow(window_id));
        }

        rc_col = rc_col.push(
            row![
                retry_btn,
                button(text("断开关闭").size(12.5).font(theme::FONT_MEDIUM))
                    .padding([7, 16])
                    .style(theme::danger_ghost_button)
                    .on_press(Message::SessionDisconnect(window_id)),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );

        let rc_overlay = container(
            container(rc_col)
                .padding([24, 32])
                .max_width(420.0)
                .style(theme::waiting_overlay_container),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill);

        stack![canvas, rc_overlay].into()
    } else if has_frame {
        if !state.ime_preedit.is_empty() {
            let preedit_pill = container(
                row![
                    icons::icon(icons::LANGUAGES, 13.0, p.accent_sky),
                    text(&state.ime_preedit)
                        .size(13)
                        .font(theme::FONT_MEDIUM)
                        .color(p.text_primary),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([6, 12])
            .style(theme::floating_pill_container);

            let preedit_overlay = container(preedit_pill)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(18)
                .align_x(Alignment::Center)
                .align_y(Alignment::End);

            stack![canvas, preedit_overlay].into()
        } else {
            canvas
        }
    } else {
        let waiting_card = container(
            column![
                container(icons::icon(icons::VIDEO, 24.0, p.accent_sky))
                    .width(Length::Fixed(52.0))
                    .height(Length::Fixed(52.0))
                    .center_x(Length::Fill)
                    .center_y(Length::Fill)
                    .style(theme::empty_icon_container),
                text("正在同步远端画面...")
                    .size(15)
                    .font(theme::FONT_SEMIBOLD)
                    .color(p.text_primary),
                text(format!(
                    "{} ({}) · {}",
                    state.handle.host_name, state.handle.host_device_id, route_label
                ))
                .size(12)
                .color(p.text_secondary),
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

    let canvas_area: Element<'a, Message> = {
        let mut layers = vec![
            Element::from(ImeCanvas::new(
                window_id,
                state.ime_passthrough
                    && !effective_view_only
                    && !menu_open
                    && !terminal_focused
                    && !state.annotation_mode
                    && !(state.chat_open && state.chat_focused),
                canvas_core,
            )),
        ];

        if state.annotation_mode && state.reconnect.is_none() {
            layers.push(view_annotation_bar(
                window_id,
                state.annotation_tool,
                state.annotation_color,
                p,
            ));
        }

        if let Some(notice) = &state.session_notice {
            let toast = container(
                row![
                    icons::icon(icons::CHECK_CIRCLE, 14.0, p.accent_green),
                    text(notice).size(12).color(p.text_primary),
                ]
                .spacing(7)
                .align_y(Alignment::Center),
            )
            .padding([7, 12])
            .style(theme::floating_pill_container);
            let notice_align_x = if state.chat_open
                || chat.is_some_and(|c| c.latest_toast.is_some())
            {
                Alignment::Start
            } else {
                Alignment::End
            };
            let overlay = container(toast)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(18)
                .align_x(notice_align_x)
                .align_y(Alignment::End);
            layers.push(overlay.into());
        }

        if state.reconnect.is_none()
            && let Some(chat_state) = chat
        {
            if state.chat_open {
                layers.push(view_controller_chat_panel(
                    window_id,
                    &state.handle.host_name,
                    chat_state,
                    p,
                ));
            } else if let Some((entry, _)) = &chat_state.latest_toast {
                layers.push(view_incoming_chat_toast(window_id, entry, p));
            }
        }

        if layers.len() == 1 {
            layers.pop().unwrap()
        } else {
            iced::widget::Stack::with_children(layers)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        }
    };

    if state.toolbar_visible {
        let win_w = state.logical_size.width;
        let show_audio_label = win_w >= 760.0;
        let active_display_idx = displays
            .iter()
            .position(|d| d.id == state.active_display_id)
            .unwrap_or(0);

        let mut bar = Row::new().spacing(5).align_y(Alignment::Center);

        // Group 1: Display & Video quality popover trigger
        let display_open = active_menu == Some(SessionToolbarMenu::Display);
        let vdisp_status = state.handle.virtual_display_status();
        let viewing_vdisp =
            vdisp_status.active && vdisp_status.display_id == Some(state.active_display_id);
        let display_label = if viewing_vdisp && win_w >= 820.0 {
            "画面·虚拟屏".to_string()
        } else if displays.len() > 1 && win_w >= 820.0 {
            format!("画面·屏{}", active_display_idx + 1)
        } else {
            "画面".to_string()
        };
        bar = bar.push(with_tooltip(
            toolbar_group_button(
                icons::MONITOR,
                display_label,
                display_open,
                display_open || viewing_vdisp,
                Message::SessionToggleToolbarMenu(window_id, SessionToolbarMenu::Display),
                p,
            ),
            "显示器切换、独享虚拟屏、画质档位、视图缩放、分辨率适配、锐化与色度",
            p,
        ));

        // Group 2: Input, Clipboard & Remote shortcuts popover trigger
        let input_open = active_menu == Some(SessionToolbarMenu::Input);
        bar = bar.push(with_tooltip(
            toolbar_group_button(
                icons::KEYBOARD,
                "控制".to_string(),
                input_open,
                input_open,
                Message::SessionToggleToolbarMenu(window_id, SessionToolbarMenu::Input),
                p,
            ),
            "剪贴板同步、跨系统键位映射、输入法直通、Ctrl+Alt+Del 与锁屏",
            p,
        ));

        // Group 3: Audio mute & volume popover trigger
        let audio_open = active_menu == Some(SessionToolbarMenu::Audio);
        let audio_icon = if state.audio_muted {
            icons::VOLUME_OFF
        } else {
            icons::VOLUME_ON
        };
        let active_tb_accent = if p.is_dark {
            p.accent_sky
        } else {
            p.accent_blue_deep
        };
        let audio_icon_color = if audio_open {
            active_tb_accent
        } else if state.audio_muted {
            p.text_muted
        } else {
            p.accent_sky
        };
        let mut audio_content = row![icons::icon(audio_icon, 13.5, audio_icon_color)]
            .spacing(4)
            .align_y(Alignment::Center);
        if show_audio_label {
            audio_content = audio_content.push(
                text(if state.audio_muted { "静音" } else { "音频" })
                    .size(12)
                    .font(if audio_open {
                        theme::FONT_SEMIBOLD
                    } else {
                        theme::FONT_MEDIUM
                    })
                    .wrapping(Wrapping::None),
            );
        }
        audio_content = audio_content.push(icons::icon(
            if audio_open {
                icons::CHEVRON_UP
            } else {
                icons::CHEVRON_DOWN
            },
            10.5,
            if audio_open {
                active_tb_accent
            } else {
                p.text_muted
            },
        ));
        bar = bar.push(with_tooltip(
            button(audio_content)
                .padding(if show_audio_label { [5, 8] } else { [5, 7] })
                .style(theme::toolbar_button(audio_open))
                .on_press(Message::SessionToggleToolbarMenu(
                    window_id,
                    SessionToolbarMenu::Audio,
                )),
            "远程声音开关与音量调节",
            p,
        ));

        // Group 4: Capture (Screenshot / Record) & Safety (View-only / Privacy) popover trigger
        let tools_open = active_menu == Some(SessionToolbarMenu::Tools);
        let rec_elapsed = state.recording_started_at.map(|t| {
            let s = t.elapsed().as_secs();
            format!("{:02}:{:02}", s / 60, s % 60)
        });
        let tools_btn: Element<'a, Message> = if let Some(elapsed) = &rec_elapsed {
            button(
                row![
                    icons::icon(icons::RECORD_DOT, 13.0, p.accent_red),
                    text(elapsed.clone())
                        .size(11.5)
                        .font(theme::FONT_MONO_BOLD)
                        .wrapping(Wrapping::None),
                    icons::icon(
                        if tools_open {
                            icons::CHEVRON_UP
                        } else {
                            icons::CHEVRON_DOWN
                        },
                        10.5,
                        p.accent_red,
                    ),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 8])
            .style(theme::toolbar_alert_button(p.accent_red))
            .on_press(Message::SessionToggleToolbarMenu(
                window_id,
                SessionToolbarMenu::Tools,
            ))
            .into()
        } else if effective_view_only || state.privacy_mode {
            let (badge_icon, badge_label) = match (effective_view_only, !granted.allow_input, state.privacy_mode) {
                (true, _, true) => (icons::SHIELD_ALERT, "防护"),
                (true, true, false) => (icons::EYE, "只读(受限)"),
                (true, false, false) => (icons::EYE, "只读"),
                (false, _, true) => (icons::SHIELD_ALERT, "隐私"),
                (false, _, false) => unreachable!(),
            };
            button(
                row![
                    icons::icon(badge_icon, 13.0, p.accent_amber),
                    text(badge_label)
                        .size(12)
                        .font(theme::FONT_SEMIBOLD)
                        .wrapping(Wrapping::None),
                    icons::icon(
                        if tools_open {
                            icons::CHEVRON_UP
                        } else {
                            icons::CHEVRON_DOWN
                        },
                        10.5,
                        p.accent_amber,
                    ),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 8])
            .style(theme::toolbar_alert_button(p.accent_amber))
            .on_press(Message::SessionToggleToolbarMenu(
                window_id,
                SessionToolbarMenu::Tools,
            ))
            .into()
        } else {
            toolbar_group_button(
                icons::GRID,
                "工具".to_string(),
                tools_open,
                tools_open,
                Message::SessionToggleToolbarMenu(window_id, SessionToolbarMenu::Tools),
                p,
            )
        };
        bar = bar.push(with_tooltip(
            tools_btn,
            "截屏、本地 MP4 录屏、只读观摩与隐私防窥模式",
            p,
        ));

        bar = bar.push(toolbar_sep());

        // Remote technical support actions: Screen Annotation Brush & Quick Chat / Link Bubbles
        if state.handle.supports_support_tools() {
            let show_support_label = win_w >= 880.0;
            let annot_active = state.annotation_mode;
            let mut annot_row = row![icons::icon(
                icons::PEN_TOOL,
                13.5,
                if annot_active {
                    p.accent_red
                } else {
                    p.text_secondary
                },
            )]
            .spacing(4)
            .align_y(Alignment::Center);
            if show_support_label || annot_active {
                annot_row = annot_row.push(
                    text("批注")
                        .size(12)
                        .font(if annot_active {
                            theme::FONT_SEMIBOLD
                        } else {
                            theme::FONT_MEDIUM
                        })
                        .wrapping(Wrapping::None),
                );
            }
            let annot_btn = button(annot_row)
                .padding(if show_support_label || annot_active {
                    [5, 9]
                } else {
                    [5, 7]
                })
                .on_press(Message::SessionToggleAnnotationMode(window_id));
            let annot_btn: Element<'a, Message> = if annot_active {
                annot_btn
                    .style(theme::toolbar_alert_button(p.accent_red))
                    .into()
            } else {
                annot_btn.style(theme::toolbar_button(false)).into()
            };
            bar = bar.push(with_tooltip(
                annot_btn,
                if annot_active {
                    "退出屏幕批注模式（或按 Esc）"
                } else {
                    "开启被控端屏幕持久批注（红圈 / 箭头 / 画笔 / 橡皮擦 / 一键清除，支持只读模式）"
                },
                p,
            ));

            let unread = chat.map(|c| c.unread).unwrap_or(0);
            let chat_open = state.chat_open;
            let mut chat_row = row![icons::icon(
                icons::MESSAGE_CIRCLE,
                13.5,
                if chat_open {
                    active_tb_accent
                } else if unread > 0 {
                    p.accent_amber
                } else {
                    p.text_secondary
                },
            )]
            .spacing(4)
            .align_y(Alignment::Center);
            if show_support_label || chat_open {
                chat_row = chat_row.push(
                    text("聊天")
                        .size(12)
                        .font(if chat_open {
                            theme::FONT_SEMIBOLD
                        } else {
                            theme::FONT_MEDIUM
                        })
                        .wrapping(Wrapping::None),
                );
            }
            if unread > 0 && !chat_open {
                chat_row = chat_row.push(
                    container(
                        text(if unread > 9 {
                            "9+".to_string()
                        } else {
                            unread.to_string()
                        })
                        .size(10)
                        .font(theme::FONT_SEMIBOLD)
                        .color(Color::WHITE),
                    )
                    .padding([1, 5])
                    .style(theme::badge_container(p.accent_red)),
                );
            }
            let chat_btn = button(chat_row)
                .padding(if show_support_label || chat_open || unread > 0 {
                    [5, 9]
                } else {
                    [5, 7]
                })
                .on_press(Message::SessionToggleChat(window_id));
            let chat_btn: Element<'a, Message> = if unread > 0 && !chat_open {
                chat_btn
                    .style(theme::toolbar_alert_button(p.accent_amber))
                    .into()
            } else {
                chat_btn.style(theme::toolbar_button(chat_open)).into()
            };
            bar = bar.push(with_tooltip(
                chat_btn,
                "打开会话内快捷聊天与发链接气泡",
                p,
            ));
        }

        // Direct high-frequency action: File Manager & Remote Terminal (normal desktop sessions)
        // or System Service badge & quick Ctrl+Alt+Del SAS trigger (system service sessions).
        if sys_service {
            let is_uac = console_status
                .as_ref()
                .is_some_and(|s| s.phase == ConsoleSessionPhase::SecureDesktopUac);
            let badge_color = if is_uac { p.accent_amber } else { p.accent_sky };
            let badge_text = if is_uac {
                "UAC 安全桌面"
            } else {
                "系统服务"
            };
            bar = bar.push(
                container(
                    row![
                        icons::icon(icons::SHIELD_CHECK, 12.5, badge_color),
                        text(badge_text)
                            .size(11.5)
                            .font(theme::FONT_SEMIBOLD)
                            .color(badge_color)
                            .wrapping(Wrapping::None),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([4, 8])
                .style(theme::badge_container(badge_color)),
            );
            if state.handle.host_os == OsKind::Windows
                && let Some(sas) = state.handle.system_sas_status()
                && sas.availability == Some(SystemSasAvailability::Available)
            {
                bar = bar.push(with_tooltip(
                    button(
                        text("Ctrl+Alt+Del")
                            .size(11.5)
                            .font(theme::FONT_MONO)
                            .wrapping(Wrapping::None),
                    )
                    .padding([5, 8])
                    .style(theme::secondary_button)
                    .on_press(Message::SessionSendSpecial(
                        window_id,
                        SpecialCombo::CtrlAltDelete,
                    )),
                    "通过 Windows 系统服务发送安全注意序列 (SendSAS)",
                    p,
                ));
            }
        } else if granted.allow_file_transfer {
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
                p,
            ));
        } else {
            bar = bar.push(with_tooltip(
                button(
                    row![
                        icons::icon(icons::FOLDER, 13.5, p.text_muted),
                        text("文件")
                            .size(12)
                            .font(theme::FONT_MEDIUM)
                            .color(p.text_muted)
                            .wrapping(Wrapping::None),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([5, 9])
                .style(theme::toolbar_button(false)),
                "被控端未授予文件传输权限",
                p,
            ));
        }

        if !state.is_secondary_display_window && state.handle.supports_terminal() {
            let term_open = state.terminal_drawer.is_some();
            bar = bar.push(with_tooltip(
                button(
                    row![
                        icons::icon(
                            icons::TERMINAL,
                            13.5,
                            if term_open {
                                active_tb_accent
                            } else {
                                p.accent_cyan
                            },
                        ),
                        text("终端")
                            .size(12)
                            .font(if term_open {
                                theme::FONT_SEMIBOLD
                            } else {
                                theme::FONT_MEDIUM
                            })
                            .wrapping(Wrapping::None),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([5, 9])
                .style(theme::toolbar_button(term_open))
                .on_press(Message::SessionToggleTerminalDrawer(window_id)),
                if term_open {
                    "收起会话内轻量远程终端抽屉"
                } else {
                    "打开会话内轻量远程终端（可一键弹出独立窗口）"
                },
                p,
            ));
        }

        bar = bar.push(Space::new().width(Length::Fill));

        // Responsive clickable Telemetry Pill (auto-adapts to window width; click for full details)
        let telemetry_open = active_menu == Some(SessionToolbarMenu::Telemetry);
        let telemetry_content = if win_w >= 1120.0 {
            row![
                status_dot(stats_color, 6.0),
                text(route_short)
                    .size(11)
                    .font(theme::FONT_SEMIBOLD)
                    .wrapping(Wrapping::None),
                text("·").size(11).wrapping(Wrapping::None),
                text(ascii_metrics_full.clone())
                    .size(11)
                    .font(theme::FONT_MONO)
                    .wrapping(Wrapping::None),
            ]
            .spacing(5)
            .align_y(Alignment::Center)
        } else if win_w >= 860.0 {
            row![
                status_dot(stats_color, 6.0),
                text(route_short)
                    .size(11)
                    .font(theme::FONT_SEMIBOLD)
                    .wrapping(Wrapping::None),
                text("·").size(11).wrapping(Wrapping::None),
                text(ascii_metrics_mid)
                    .size(11)
                    .font(theme::FONT_MONO)
                    .wrapping(Wrapping::None),
            ]
            .spacing(5)
            .align_y(Alignment::Center)
        } else if win_w >= 720.0 {
            row![
                status_dot(stats_color, 6.0),
                text(route_short)
                    .size(11)
                    .font(theme::FONT_SEMIBOLD)
                    .wrapping(Wrapping::None),
                text("·").size(11).wrapping(Wrapping::None),
                text(ascii_metrics_compact)
                    .size(11)
                    .font(theme::FONT_MONO)
                    .wrapping(Wrapping::None),
            ]
            .spacing(4)
            .align_y(Alignment::Center)
        } else {
            row![
                status_dot(stats_color, 6.0),
                text(ascii_metrics_tiny)
                    .size(11)
                    .font(theme::FONT_MONO)
                    .wrapping(Wrapping::None),
            ]
            .spacing(4)
            .align_y(Alignment::Center)
        };

        bar = bar.push(with_tooltip(
            button(telemetry_content)
                .padding([4, 8])
                .style(theme::telemetry_pill_button(stats_color, telemetry_open))
                .on_press(Message::SessionToggleToolbarMenu(
                    window_id,
                    SessionToolbarMenu::Telemetry,
                )),
            "点击查看完整链路遥测详情",
            p,
        ));

        // Direct window controls: Fullscreen, Collapse, Disconnect (always visible!)
        bar = bar.push(with_tooltip(
            button(icons::icon(
                if state.fullscreen {
                    icons::MINIMIZE
                } else {
                    icons::MAXIMIZE
                },
                13.5,
                if state.fullscreen {
                    active_tb_accent
                } else {
                    p.text_secondary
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
            p,
        ));

        bar = bar.push(with_tooltip(
            button(icons::icon(icons::CHEVRON_UP, 14.0, p.text_secondary))
                .padding([5, 7])
                .style(theme::toolbar_button(false))
                .on_press(Message::SessionToggleToolbar(window_id)),
            "收起工具栏（顶部悬浮胶囊模式）",
            p,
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

        let body: Element<'a, Message> = if let Some(menu) = active_menu {
            let backdrop = mouse_area(
                container(Space::new())
                    .width(Length::Fill)
                    .height(Length::Fill),
            )
            .on_press(Message::SessionCloseToolbarMenu(window_id))
            .on_right_press(Message::SessionCloseToolbarMenu(window_id))
            .interaction(mouse::Interaction::Idle);

            let popover_layer = view_toolbar_popover(
                window_id,
                state,
                menu,
                &displays,
                route_label,
                &telemetry,
                stats_color,
                rec_elapsed,
                p,
            );

            stack![canvas_area, backdrop, popover_layer].into()
        } else {
            canvas_area
        };

        let mut workspace_col = column![
            container(bar)
                .padding([6, 10])
                .width(Length::Fill)
                .style(theme::toolbar_container),
            container(body)
                .width(Length::Fill)
                .height(if state.terminal_drawer.is_some() {
                    Length::FillPortion(3)
                } else {
                    Length::Fill
                })
                .style(theme::session_canvas_container),
        ];

        if let Some(panel) = &state.terminal_drawer {
            workspace_col =
                workspace_col.push(crate::ui::terminal::view_terminal_drawer(window_id, panel, p));
        }

        container(workspace_col)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::session_canvas_container)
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
                    .color(p.text_primary)
                    .wrapping(Wrapping::None),
                text("·").size(12).color(p.text_muted),
                text(compact_stats)
                    .size(11.5)
                    .font(theme::FONT_MONO)
                    .color(p.text_secondary)
                    .wrapping(Wrapping::None),
                button(
                    row![
                        icons::icon(icons::CHEVRON_DOWN, 13.0, p.text_primary),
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

        let overlay = container(mouse_area(floating_pill).interaction(mouse::Interaction::Idle))
            .width(Length::Fill)
            .padding([10, 0])
            .center_x(Length::Fill);

        container(stack![canvas_area, overlay])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::session_canvas_container)
            .into()
    }
}

#[allow(clippy::too_many_arguments)]
fn view_toolbar_popover<'a>(
    window_id: window::Id,
    state: &'a SessionWindowState,
    menu: SessionToolbarMenu,
    displays: &[DisplayInfo],
    route_label: &'static str,
    telemetry: &entangle_core::SessionTelemetry,
    stats_color: Color,
    rec_elapsed: Option<String>,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let win_w = state.logical_size.width.max(360.0);
    let win_h = state.logical_size.height.max(320.0);
    let max_popover_h = (win_h - 68.0).max(200.0);

    let (panel_width, align_right, anchor_left, content): (f32, bool, f32, Element<'a, Message>) =
        match menu {
            SessionToolbarMenu::Display => (
                368.0,
                false,
                10.0,
                view_display_popover(window_id, state, displays, p),
            ),
            SessionToolbarMenu::Input => {
                let left = if displays.len() > 1 && win_w >= 820.0 {
                    108.0
                } else {
                    82.0
                };
                (316.0, false, left, view_input_popover(window_id, state, p))
            }
            SessionToolbarMenu::Audio => {
                let left = if displays.len() > 1 && win_w >= 820.0 {
                    182.0
                } else {
                    156.0
                };
                (268.0, false, left, view_audio_popover(window_id, state, p))
            }
            SessionToolbarMenu::Tools => {
                let mut left = if displays.len() > 1 && win_w >= 820.0 {
                    182.0
                } else {
                    156.0
                };
                left += if win_w >= 760.0 { 76.0 } else { 48.0 };
                (
                    292.0,
                    false,
                    left,
                    view_tools_popover(window_id, state, rec_elapsed, p),
                )
            }
            SessionToolbarMenu::Telemetry => (
                300.0,
                true,
                0.0,
                view_telemetry_popover(state, route_label, telemetry, stats_color, p),
            ),
        };

    let effective_width = panel_width.min((win_w - 20.0).max(220.0));

    let inner = scrollable(container(content).padding([12, 14]).width(Length::Fill))
        .direction(theme::slim_scrollbar())
        .style(theme::scrollable_style);

    let card = container(inner)
        .width(Length::Fixed(effective_width))
        .max_height(max_popover_h)
        .style(theme::toolbar_popover_container);

    // Swallow clicks inside the popover body so clicking labels/padding never dismisses it
    let guarded_card = mouse_area(card)
        .on_press(Message::NoOp)
        .on_right_press(Message::NoOp)
        .interaction(mouse::Interaction::Idle);

    if align_right {
        container(guarded_card)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(Padding {
                top: 6.0,
                right: 12.0,
                bottom: 10.0,
                left: 10.0,
            })
            .align_x(Alignment::End)
            .align_y(Alignment::Start)
            .into()
    } else {
        let clamped_left = anchor_left
            .min((win_w - effective_width - 10.0).max(8.0))
            .max(8.0);
        container(guarded_card)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(Padding {
                top: 6.0,
                right: 10.0,
                bottom: 10.0,
                left: clamped_left,
            })
            .align_x(Alignment::Start)
            .align_y(Alignment::Start)
            .into()
    }
}

fn view_display_popover<'a>(
    window_id: window::Id,
    state: &'a SessionWindowState,
    displays: &[DisplayInfo],
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let mut col = Column::new().spacing(11);

    // 1. Remote Displays
    if !displays.is_empty() {
        let mut header = row![
            text("显示器")
                .size(11.5)
                .font(theme::FONT_SEMIBOLD)
                .color(p.text_secondary),
            Space::new().width(Length::Fill),
        ]
        .align_y(Alignment::Center);

        if displays.len() > 1 {
            header = header.push(
                text("Ctrl/Cmd+Alt+1..9")
                    .size(10.5)
                    .font(theme::FONT_MONO)
                    .color(p.text_muted),
            );
        }

        let vdisp_status = state.handle.virtual_display_status();
        let mut disp_rows = Column::new().spacing(6);
        for chunk in displays.chunks(2) {
            let mut r = Row::new().spacing(6);
            for disp in chunk {
                let idx = displays
                    .iter()
                    .position(|d| d.id == disp.id)
                    .unwrap_or(0);
                let is_selected = disp.id == state.active_display_id;
                let is_virtual = vdisp_status.active && vdisp_status.display_id == Some(disp.id);
                let primary_tag = if disp.is_primary { " 主" } else { "" };
                let label = if is_virtual {
                    let scale_tag = if disp.scale_factor >= 1.5 {
                        " HiDPI"
                    } else {
                        ""
                    };
                    if disp.width > 0 && disp.height > 0 {
                        format!("虚拟屏 · {}×{}{scale_tag}", disp.width, disp.height)
                    } else {
                        "虚拟屏".to_string()
                    }
                } else if disp.width > 0 && disp.height > 0 {
                    format!("屏{}{primary_tag} · {}×{}", idx + 1, disp.width, disp.height)
                } else {
                    format!("屏{}{primary_tag}", idx + 1)
                };
                r = r.push(
                    button(
                        text(label)
                            .size(11.5)
                            .font(if is_selected {
                                theme::FONT_SEMIBOLD
                            } else {
                                theme::FONT_MEDIUM
                            })
                            .wrapping(Wrapping::None),
                    )
                    .width(Length::FillPortion(1))
                    .padding([6, 8])
                    .style(theme::chip_button(is_selected))
                    .on_press(Message::SessionSelectDisplay(window_id, disp.id)),
                );
            }
            disp_rows = disp_rows.push(r);
        }

        if !state.is_secondary_display_window && vdisp_status.supported {
            let vdisp_active = vdisp_status.active;
            let subtitle = if vdisp_active {
                "已按主控视口动态匹配分辨率与 HiDPI（断开自动销毁）"
            } else {
                "按主控视口分辨率/HiDPI 创建独立虚拟屏，不打乱物理屏窗口"
            };
            disp_rows = disp_rows.push(
                button(
                    row![
                        icons::icon(
                            icons::SPARKLES,
                            14.0,
                            if vdisp_active {
                                p.accent_cyan
                            } else {
                                p.text_secondary
                            },
                        ),
                        column![
                            text("主动独享虚拟屏 (macOS)")
                                .size(12)
                                .font(theme::FONT_SEMIBOLD)
                                .color(p.text_primary),
                            text(subtitle).size(10.5).color(p.text_secondary),
                        ]
                        .spacing(2)
                        .width(Length::Fill),
                        state_badge(vdisp_active, p.accent_cyan),
                    ]
                    .spacing(9)
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([8, 10])
                .style(theme::popover_toggle_card(vdisp_active, p.accent_cyan))
                .on_press(Message::SessionToggleExclusiveVirtualDisplay(window_id)),
            );
        }

        if displays.len() > 1
            && !state.is_secondary_display_window
            && let Some(other) = displays.iter().find(|d| d.id != state.active_display_id)
        {
            disp_rows = disp_rows.push(
                button(
                    row![
                        icons::icon(icons::SPLIT_WINDOW, 13.0, p.accent_sky),
                        text("在独立窗口分窗显示另一块屏幕")
                            .size(11.5)
                            .font(theme::FONT_MEDIUM)
                            .wrapping(Wrapping::None),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([6, 10])
                .style(theme::secondary_button)
                .on_press(Message::SessionPopOutDisplay(window_id, other.id)),
            );
        }

        col = col.push(column![header, disp_rows].spacing(6));
        col = col.push(rule::horizontal(1).style(theme::rule_style));
    }

    // 2. Quality Preset
    let quality_row = row![
        segmented_choice(
            "自动",
            state.quality == QualityPreset::Auto,
            Message::SessionSetQuality(window_id, QualityPreset::Auto),
        ),
        segmented_choice(
            "超清",
            state.quality == QualityPreset::Ultra,
            Message::SessionSetQuality(window_id, QualityPreset::Ultra),
        ),
        segmented_choice(
            "均衡",
            state.quality == QualityPreset::Balanced,
            Message::SessionSetQuality(window_id, QualityPreset::Balanced),
        ),
        segmented_choice(
            "低延迟",
            state.quality == QualityPreset::LowLatency,
            Message::SessionSetQuality(window_id, QualityPreset::LowLatency),
        ),
    ]
    .spacing(5);
    col = col.push(
        column![
            section_label(icons::SLIDERS, "画质与码率档位", state.quality.label(), p),
            quality_row,
        ]
        .spacing(6),
    );

    // 2b. Maximum FPS Cap (bandwidth saver)
    let fps_cap_hint = match state.max_fps_cap {
        None => "跟随屏幕与画质",
        Some(60) => "≤ 60 fps",
        Some(30) => "≤ 30 fps · 省带宽",
        Some(20) => "≤ 20 fps · 较省流",
        Some(15) => "≤ 15 fps · 极致省流",
        Some(_) => "自定义上限",
    };
    let fps_row = row![
        segmented_choice(
            "自动",
            state.max_fps_cap.is_none(),
            Message::SessionSetMaxFpsCap(window_id, None),
        ),
        segmented_choice(
            "60",
            state.max_fps_cap == Some(60),
            Message::SessionSetMaxFpsCap(window_id, Some(60)),
        ),
        segmented_choice(
            "30",
            state.max_fps_cap == Some(30),
            Message::SessionSetMaxFpsCap(window_id, Some(30)),
        ),
        segmented_choice(
            "20",
            state.max_fps_cap == Some(20),
            Message::SessionSetMaxFpsCap(window_id, Some(20)),
        ),
        segmented_choice(
            "15",
            state.max_fps_cap == Some(15),
            Message::SessionSetMaxFpsCap(window_id, Some(15)),
        ),
    ]
    .spacing(5);
    col = col.push(
        column![
            section_label(icons::ZAP, "最高帧率上限", fps_cap_hint, p),
            fps_row,
        ]
        .spacing(6),
    );

    // 3. View Scale Mode
    let scale_row = row![
        segmented_choice(
            "等比适应",
            state.scale_mode == ViewScaleMode::Fit,
            Message::SessionSetScaleMode(window_id, ViewScaleMode::Fit),
        ),
        segmented_choice(
            "1:1 原寸",
            state.scale_mode == ViewScaleMode::Original,
            Message::SessionSetScaleMode(window_id, ViewScaleMode::Original),
        ),
        segmented_choice(
            "拉伸铺满",
            state.scale_mode == ViewScaleMode::Stretch,
            Message::SessionSetScaleMode(window_id, ViewScaleMode::Stretch),
        ),
    ]
    .spacing(5);
    col = col.push(
        column![
            section_label(icons::FIT_SCREEN, "视图缩放", state.scale_mode.label(), p),
            scale_row,
        ]
        .spacing(6),
    );

    // 4. Resolution Adapt Mode
    let adapt_row = row![
        segmented_choice(
            "视口适配",
            state.adapt_mode == ResolutionAdaptMode::ViewportScale,
            Message::SessionSetAdaptMode(window_id, ResolutionAdaptMode::ViewportScale),
        ),
        segmented_choice(
            "匹配分辨率",
            state.adapt_mode == ResolutionAdaptMode::MatchDisplay,
            Message::SessionSetAdaptMode(window_id, ResolutionAdaptMode::MatchDisplay),
        ),
        segmented_choice(
            "远端原画",
            state.adapt_mode == ResolutionAdaptMode::Native,
            Message::SessionSetAdaptMode(window_id, ResolutionAdaptMode::Native),
        ),
    ]
    .spacing(5);
    col = col.push(
        column![
            section_label(icons::RESOLUTION, "分辨率适配", state.adapt_mode.label(), p),
            adapt_row,
        ]
        .spacing(6),
    );

    col = col.push(rule::horizontal(1).style(theme::rule_style));

    // 5. Sharpen & Chroma 4:4:4
    let is_444 = state.chroma_mode == ChromaMode::Yuv444;
    let clarity_row = row![
        button(
            row![
                icons::icon(
                    icons::SPARKLES,
                    13.0,
                    if state.sharpen_enabled {
                        p.accent_sky
                    } else {
                        p.text_secondary
                    },
                ),
                text(if state.sharpen_enabled {
                    "GPU 锐化 · 开"
                } else {
                    "GPU 锐化 · 关"
                })
                .size(11.5)
                .font(theme::FONT_MEDIUM)
                .wrapping(Wrapping::None),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        )
        .width(Length::FillPortion(1))
        .padding([6, 8])
        .style(theme::toolbar_button(state.sharpen_enabled))
        .on_press(Message::SessionToggleSharpen(window_id)),
        button(
            row![
                text(if is_444 {
                    "4:4:4 锐彩 · 开"
                } else {
                    "4:2:0 标准色度"
                })
                .size(11.5)
                .font(theme::FONT_MEDIUM)
                .wrapping(Wrapping::None),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        )
        .width(Length::FillPortion(1))
        .padding([6, 8])
        .style(theme::toolbar_button(is_444))
        .on_press(Message::SessionSetChromaMode(
            window_id,
            state.chroma_mode.toggle(),
        )),
    ]
    .spacing(6);

    col = col.push(clarity_row);

    col.into()
}

fn view_input_popover<'a>(
    window_id: window::Id,
    state: &'a SessionWindowState,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let granted = state.handle.granted_permissions();
    let mut col = Column::new().spacing(11);

    if !granted.allow_input {
        col = col.push(
            container(
                row![
                    icons::icon(icons::SHIELD_ALERT, 13.5, p.accent_amber),
                    text("当前会话已被被控端限制为只读观摩，键鼠输入已禁用")
                        .size(11.5)
                        .color(p.accent_amber),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([7, 9])
            .width(Length::Fill)
            .style(theme::alert_card_container(p.accent_amber)),
        );
    }

    // 1. Bidirectional Clipboard
    let cb_active = state.clipboard_enabled && granted.allow_clipboard;
    let mut cb_btn = button(
        row![
            icons::icon(
                icons::CLIPBOARD,
                14.0,
                if cb_active {
                    p.accent_sky
                } else {
                    p.text_secondary
                },
            ),
            column![
                text("双向剪贴板同步")
                    .size(12)
                    .font(theme::FONT_SEMIBOLD)
                    .color(p.text_primary),
                text(if granted.allow_clipboard {
                    "本机与远端自动同步文本、图片与文件"
                } else {
                    "被控端未授予剪贴板同步权限"
                })
                .size(10.5)
                .color(p.text_secondary),
            ]
            .spacing(2)
            .width(Length::Fill),
            state_badge(cb_active, p.accent_sky),
        ]
        .spacing(9)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .padding([8, 10])
    .style(theme::popover_toggle_card(cb_active, p.accent_sky));
    if granted.allow_clipboard {
        cb_btn = cb_btn.on_press(Message::SessionToggleClipboard(window_id));
    }
    col = col.push(cb_btn);

    // 2. Keymap Mode
    let is_smart = matches!(state.keymap_mode, KeyMapMode::SmartCrossOs);
    col = col.push(
        column![
            section_label(
                icons::KEYBOARD,
                "键位映射",
                if is_smart {
                    "Cmd ↔ Ctrl 智能互转"
                } else {
                    "物理键位原样透传"
                },
                p,
            ),
            row![
                segmented_choice(
                    "智能跨系统",
                    is_smart,
                    Message::SessionSetKeyMapMode(window_id, KeyMapMode::SmartCrossOs),
                ),
                segmented_choice(
                    "原样透传",
                    !is_smart,
                    Message::SessionSetKeyMapMode(window_id, KeyMapMode::Raw),
                ),
            ]
            .spacing(6),
        ]
        .spacing(6),
    );

    // 3. IME Mode
    col = col.push(
        column![
            section_label(
                icons::LANGUAGES,
                "输入法模式",
                if state.ime_passthrough {
                    "本机输入法直传"
                } else {
                    "使用远端输入法"
                },
                p,
            ),
            row![
                segmented_choice(
                    "IME 直通",
                    state.ime_passthrough,
                    Message::SessionSetImePassthrough(window_id, true),
                ),
                segmented_choice(
                    "物理键码",
                    !state.ime_passthrough,
                    Message::SessionSetImePassthrough(window_id, false),
                ),
            ]
            .spacing(6),
        ]
        .spacing(6),
    );

    // 3b. Trackpad Gestures & Side Buttons
    let native_side_btn = state.side_button_mode == SideButtonMode::NativePassthrough;
    col = col.push(
        column![
            section_label(
                icons::MOUSE_POINTER,
                "触控板手势",
                if state.trackpad_gestures {
                    "平滑惯性滚动 · 双指捏合缩放 · 轻扫"
                } else {
                    "仅平滑滚动（已停用捏合与轻扫）"
                },
                p,
            ),
            row![
                segmented_choice(
                    "手势开启",
                    state.trackpad_gestures,
                    Message::SessionSetTrackpadGestures(window_id, true),
                ),
                segmented_choice(
                    "仅滚动",
                    !state.trackpad_gestures,
                    Message::SessionSetTrackpadGestures(window_id, false),
                ),
            ]
            .spacing(6),
        ]
        .spacing(6),
    );
    col = col.push(
        column![
            section_label(
                icons::ARROW_LEFT_RIGHT,
                "鼠标侧键",
                if native_side_btn {
                    "原生 Button 4/5 透传"
                } else if state.handle.host_os == OsKind::MacOs {
                    "映射为 Cmd+[/]（兼容访达/Safari）"
                } else {
                    "映射为前进/后退导航"
                },
                p,
            ),
            row![
                segmented_choice(
                    "原生透传",
                    native_side_btn,
                    Message::SessionSetSideButtonMode(
                        window_id,
                        SideButtonMode::NativePassthrough,
                    ),
                ),
                segmented_choice(
                    "导航快捷键",
                    !native_side_btn,
                    Message::SessionSetSideButtonMode(
                        window_id,
                        SideButtonMode::NavigateShortcut,
                    ),
                ),
            ]
            .spacing(6),
        ]
        .spacing(6),
    );

    col = col.push(rule::horizontal(1).style(theme::rule_style));

    // 4. Remote Special Combos
    col = col.push(
        column![
            text("远端系统快捷键")
                .size(11.5)
                .font(theme::FONT_SEMIBOLD)
                .color(p.text_secondary),
            row![
                button(
                    container(
                        text("Ctrl+Alt+Del")
                            .size(11.5)
                            .font(theme::FONT_MONO)
                            .wrapping(Wrapping::None)
                    )
                    .width(Length::Fill)
                    .center_x(Length::Fill)
                )
                .width(Length::FillPortion(1))
                .padding([7, 8])
                .style(theme::secondary_button)
                .on_press(Message::SessionSendSpecial(
                    window_id,
                    SpecialCombo::CtrlAltDelete,
                )),
                button(
                    container(
                        row![
                            icons::icon(icons::LOCK, 12.5, p.text_primary),
                            text("锁定屏幕")
                                .size(11.5)
                                .font(theme::FONT_MEDIUM)
                                .wrapping(Wrapping::None),
                        ]
                        .spacing(5)
                        .align_y(Alignment::Center)
                    )
                    .width(Length::Fill)
                    .center_x(Length::Fill)
                )
                .width(Length::FillPortion(1))
                .padding([7, 8])
                .style(theme::secondary_button)
                .on_press(Message::SessionSendSpecial(
                    window_id,
                    SpecialCombo::LockScreen,
                )),
            ]
            .spacing(6),
        ]
        .spacing(6),
    );

    col.into()
}

fn view_audio_popover<'a>(
    window_id: window::Id,
    state: &'a SessionWindowState,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let granted = state.handle.granted_permissions();
    let pct = (state.audio_volume * 100.0).round() as u32;
    let status_text = if !granted.allow_audio {
        "被控端未授权".to_string()
    } else if state.audio_muted {
        "已静音".to_string()
    } else {
        format!("{pct}%")
    };

    let mut mute_btn = button(
        row![
            icons::icon(
                if state.audio_muted || !granted.allow_audio {
                    icons::VOLUME_OFF
                } else {
                    icons::VOLUME_ON
                },
                14.0,
                if state.audio_muted || !granted.allow_audio {
                    p.text_muted
                } else {
                    p.accent_sky
                },
            ),
            text(if !granted.allow_audio {
                "未授权"
            } else if state.audio_muted {
                "取消静音"
            } else {
                "静音"
            })
            .size(11.5)
            .font(theme::FONT_MEDIUM)
            .wrapping(Wrapping::None),
        ]
        .spacing(5)
        .align_y(Alignment::Center),
    )
    .padding([6, 9])
    .style(theme::toolbar_button(
        granted.allow_audio && !state.audio_muted,
    ));
    if granted.allow_audio {
        mute_btn = mute_btn.on_press(Message::SessionToggleAudioMute(window_id));
    }

    column![
        row![
            text("远程音频")
                .size(12)
                .font(theme::FONT_SEMIBOLD)
                .color(p.text_primary),
            Space::new().width(Length::Fill),
            text(status_text)
                .size(11.5)
                .font(theme::FONT_MONO)
                .color(if state.audio_muted || !granted.allow_audio {
                    p.text_muted
                } else {
                    p.accent_sky
                }),
        ]
        .align_y(Alignment::Center),
        row![
            mute_btn,
            slider(0.0..=1.2, state.audio_volume, move |v| {
                Message::SessionAudioVolume(window_id, v)
            })
            .step(0.05_f32)
            .width(Length::Fill)
            .style(theme::slider_style),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    ]
    .spacing(10)
    .into()
}

fn view_tools_popover<'a>(
    window_id: window::Id,
    state: &'a SessionWindowState,
    rec_elapsed: Option<String>,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let is_recording = rec_elapsed.is_some();
    let rec_label = match rec_elapsed {
        Some(elapsed) => format!("停止 {elapsed}"),
        None => "MP4 录屏".to_string(),
    };

    let capture_row = row![
        button(
            container(
                row![
                    icons::icon(icons::CAMERA, 13.5, p.text_primary),
                    text("原画截屏")
                        .size(12)
                        .font(theme::FONT_MEDIUM)
                        .wrapping(Wrapping::None),
                ]
                .spacing(5)
                .align_y(Alignment::Center)
            )
            .width(Length::Fill)
            .center_x(Length::Fill)
        )
        .width(Length::FillPortion(1))
        .padding([7, 8])
        .style(theme::secondary_button)
        .on_press(Message::SessionTakeScreenshot(window_id)),
        button(
            container(
                row![
                    icons::icon(
                        icons::RECORD_DOT,
                        13.5,
                        if is_recording {
                            p.accent_red
                        } else {
                            p.text_secondary
                        },
                    ),
                    text(rec_label)
                        .size(12)
                        .font(if is_recording {
                            theme::FONT_MONO_BOLD
                        } else {
                            theme::FONT_MEDIUM
                        })
                        .wrapping(Wrapping::None),
                ]
                .spacing(5)
                .align_y(Alignment::Center)
            )
            .width(Length::Fill)
            .center_x(Length::Fill)
        )
        .width(Length::FillPortion(1))
        .padding([7, 8])
        .style(move |t, s| {
            if is_recording {
                theme::toolbar_alert_button(p.accent_red)(t, s)
            } else {
                theme::toolbar_button(false)(t, s)
            }
        })
        .on_press(Message::SessionToggleRecording(window_id)),
    ]
    .spacing(6);

    let granted = state.handle.granted_permissions();
    let effective_view_only = state.view_only || !granted.allow_input;
    let mut view_only_card = button(
        row![
            icons::icon(
                if effective_view_only {
                    icons::EYE
                } else {
                    icons::EYE_OFF
                },
                14.0,
                if effective_view_only {
                    p.accent_amber
                } else {
                    p.text_secondary
                },
            ),
            column![
                text("只读观摩模式")
                    .size(12)
                    .font(theme::FONT_SEMIBOLD)
                    .color(p.text_primary),
                text(if !granted.allow_input {
                    "被控端限制为只读观摩，无法开启键鼠操作"
                } else {
                    "仅观看画面，不向远端发送键鼠操作"
                })
                .size(10.5)
                .color(p.text_secondary),
            ]
            .spacing(2)
            .width(Length::Fill),
            state_badge(effective_view_only, p.accent_amber),
        ]
        .spacing(9)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .padding([8, 10])
    .style(theme::popover_toggle_card(
        effective_view_only,
        p.accent_amber,
    ));
    if granted.allow_input {
        view_only_card = view_only_card.on_press(Message::SessionToggleViewOnly(window_id));
    }

    let privacy_card = button(
        row![
            icons::icon(
                icons::SHIELD_ALERT,
                14.0,
                if state.privacy_mode {
                    p.accent_amber
                } else {
                    p.text_secondary
                },
            ),
            column![
                text("隐私防窥模式")
                    .size(12)
                    .font(theme::FONT_SEMIBOLD)
                    .color(p.text_primary),
                text("黑屏遮蔽被控端显示器并锁定本地键鼠")
                    .size(10.5)
                    .color(p.text_secondary),
            ]
            .spacing(2)
            .width(Length::Fill),
            state_badge(state.privacy_mode, p.accent_amber),
        ]
        .spacing(9)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .padding([8, 10])
    .style(theme::popover_toggle_card(
        state.privacy_mode,
        p.accent_amber,
    ))
    .on_press(Message::SessionTogglePrivacyMode(window_id));

    column![
        column![
            text("画面捕获")
                .size(11.5)
                .font(theme::FONT_SEMIBOLD)
                .color(p.text_secondary),
            capture_row,
        ]
        .spacing(6),
        rule::horizontal(1).style(theme::rule_style),
        column![
            text("会话防护")
                .size(11.5)
                .font(theme::FONT_SEMIBOLD)
                .color(p.text_secondary),
            view_only_card,
            privacy_card,
        ]
        .spacing(7),
    ]
    .spacing(10)
    .into()
}

fn view_telemetry_popover<'a>(
    state: &'a SessionWindowState,
    route_label: &'static str,
    telemetry: &entangle_core::SessionTelemetry,
    stats_color: Color,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let resolution = if telemetry.frame_width > 0 && telemetry.frame_height > 0 {
        format!("{} × {}", telemetry.frame_width, telemetry.frame_height)
    } else {
        "等待画面...".into()
    };
    let codec_desc = if telemetry.codec_label.is_empty() {
        "协商中...".into()
    } else if telemetry.chroma_444 {
        format!("{} (4:4:4 锐彩)", telemetry.codec_label)
    } else {
        telemetry.codec_label.clone()
    };

    column![
        row![
            status_dot(stats_color, 7.0),
            text(&state.handle.host_name)
                .size(12.5)
                .font(theme::FONT_SEMIBOLD)
                .color(p.text_primary),
            Space::new().width(Length::Fill),
            container(
                text(route_label)
                    .size(10.5)
                    .font(theme::FONT_MEDIUM)
                    .wrapping(Wrapping::None)
            )
            .padding([2, 7])
            .style(theme::badge_container(stats_color)),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
        rule::horizontal(1).style(theme::rule_style),
        telemetry_row("设备 ID", state.handle.host_device_id.to_string(), true, p),
        telemetry_row("视频分辨率", resolution, true, p),
        telemetry_row("往返延迟", format!("{:.1} ms", telemetry.rtt_ms), true, p),
        telemetry_row(
            "帧率 / 码率",
            if let Some(target) = telemetry.target_fps {
                format!(
                    "{:.0} / {target} fps · {:.1} Mbps",
                    telemetry.fps, telemetry.rx_mbps
                )
            } else {
                format!("{:.0} fps · {:.1} Mbps", telemetry.fps, telemetry.rx_mbps)
            },
            true,
            p,
        ),
        telemetry_row("视频解码", codec_desc, false, p),
    ]
    .spacing(7)
    .into()
}

fn telemetry_row<'a>(
    label: &'static str,
    value: String,
    mono: bool,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    row![
        text(label).size(11.5).color(p.text_secondary),
        Space::new().width(Length::Fill),
        text(value)
            .size(11.5)
            .font(if mono {
                theme::FONT_MONO
            } else {
                theme::FONT_MEDIUM
            })
            .color(p.text_primary),
    ]
    .align_y(Alignment::Center)
    .into()
}

fn toolbar_group_button<'a>(
    svg_bytes: &'static [u8],
    label: String,
    active: bool,
    open: bool,
    on_press: Message,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let active_accent = if p.is_dark {
        p.accent_sky
    } else {
        p.accent_blue_deep
    };
    let icon_color = if active {
        active_accent
    } else {
        p.text_secondary
    };
    let chev_color = if open { active_accent } else { p.text_muted };
    button(
        row![
            icons::icon(svg_bytes, 13.0, icon_color),
            text(label)
                .size(12)
                .font(if active {
                    theme::FONT_SEMIBOLD
                } else {
                    theme::FONT_MEDIUM
                })
                .wrapping(Wrapping::None),
            icons::icon(
                if open {
                    icons::CHEVRON_UP
                } else {
                    icons::CHEVRON_DOWN
                },
                10.5,
                chev_color,
            ),
        ]
        .spacing(4)
        .align_y(Alignment::Center),
    )
    .padding([5, 8])
    .style(theme::toolbar_button(active))
    .on_press(on_press)
    .into()
}

fn section_label<'a>(
    svg_bytes: &'static [u8],
    title: &'static str,
    current: &'static str,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    row![
        icons::icon(svg_bytes, 12.5, p.text_muted),
        text(title)
            .size(11.5)
            .font(theme::FONT_SEMIBOLD)
            .color(p.text_secondary),
        Space::new().width(Length::Fill),
        text(current).size(11).color(p.accent_sky),
    ]
    .spacing(5)
    .align_y(Alignment::Center)
    .into()
}

fn segmented_choice<'a>(
    label: &'static str,
    active: bool,
    on_press: Message,
) -> Element<'a, Message> {
    button(
        container(
            text(label)
                .size(11.5)
                .font(if active {
                    theme::FONT_SEMIBOLD
                } else {
                    theme::FONT_MEDIUM
                })
                .wrapping(Wrapping::None),
        )
        .width(Length::Fill)
        .center_x(Length::Fill),
    )
    .width(Length::FillPortion(1))
    .padding([6, 6])
    .style(theme::chip_button(active))
    .on_press(on_press)
    .into()
}

fn state_badge<'a>(active: bool, accent: Color) -> Element<'a, Message> {
    if active {
        container(
            text("已开启")
                .size(10.5)
                .font(theme::FONT_SEMIBOLD)
                .wrapping(Wrapping::None),
        )
        .padding([2, 7])
        .style(theme::badge_container(accent))
        .into()
    } else {
        container(
            text("关闭")
                .size(10.5)
                .font(theme::FONT_MEDIUM)
                .wrapping(Wrapping::None),
        )
        .padding([2, 7])
        .style(theme::neutral_pill_container)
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
    } else if lower.contains("mediafoundation") {
        if lower.contains("265") || lower.contains("hevc") {
            if is_hardware {
                "MFT H265 HW".into()
            } else {
                "MFT H265 SW".into()
            }
        } else if is_hardware {
            "MFT H264 HW".into()
        } else {
            "MFT H264 SW".into()
        }
    } else if lower.contains("lossless") {
        "444".into()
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
    p: &'static UiPalette,
) -> Element<'a, Message> {
    tooltip(
        content,
        container(text(tip).size(11.5).color(p.text_primary))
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

fn telemetry_color(rtt_ms: f32, fps: f32, p: &'static UiPalette) -> Color {
    if fps <= 0.1 && rtt_ms <= 0.1 {
        p.accent_sky
    } else if rtt_ms < 30.0 {
        p.accent_green
    } else if rtt_ms < 80.0 {
        p.accent_sky
    } else if rtt_ms < 150.0 {
        p.accent_amber
    } else {
        p.accent_red
    }
}
