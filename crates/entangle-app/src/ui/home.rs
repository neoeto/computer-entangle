use std::time::{SystemTime, UNIX_EPOCH};

use entangle_identity::ThemeMode;
use entangle_proto::{OsKind, SessionMode};
use entangle_transport::WanSignalingStatus;
use iced::widget::tooltip::Position;
use iced::widget::{
    Column, Row, Space, button, checkbox, column, container, row, rule, scrollable, stack, svg,
    text, text_input, toggler, tooltip,
};
use iced::{Alignment, Color, Element, Length};

use crate::app::{AddressBookEditor, EntangleApp, PeerOnlineState};
use crate::message::{ConnectIntent, HomeTab, Message, PermissionKind};
use crate::ui::icons;
use crate::ui::settings::view_settings;
use crate::ui::theme::{self, UiPalette};

const APP_ICON_SVG: &[u8] = include_bytes!("../../../../assets/icon.svg");

pub fn view_home(app: &EntangleApp) -> Element<'_, Message> {
    let p = app.palette();
    let left_panel = view_local_host_panel(app);
    let right_panel = view_right_workspace(app);

    let body = container(
        row![left_panel, right_panel]
            .spacing(16)
            .padding(16)
            .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .style(theme::root_container);

    // Keep the root widget type permanently as `Stack` so showing/dismissing the
    // floating toast never recreates the subtree and resets `scrollable` offsets.
    let mut root = stack![body];
    if let Some(note) = &app.status_banner {
        let toast = container(
            row![
                icons::icon(icons::CHECK_CIRCLE, 15.0, p.accent_green),
                text(note).size(12.5).color(p.text_primary),
                button(icons::icon(icons::CLOSE, 13.0, p.text_secondary))
                    .padding([3, 5])
                    .style(theme::ghost_button)
                    .on_press(Message::DismissStatusBanner),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([9, 12])
        .style(theme::floating_pill_container);

        let overlay = container(toast)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(22)
            .align_x(Alignment::End)
            .align_y(Alignment::End);

        root = root.push(overlay);
    }
    root.into()
}

fn view_local_host_panel(app: &EntangleApp) -> Element<'_, Message> {
    let p = app.palette();
    let device_id = app.identity.device_id().as_str().to_string();
    let ips_text = if app.local_ips.is_empty() {
        format!("127.0.0.1:{}", app.listen_port)
    } else {
        app.local_ips
            .iter()
            .map(|ip| format!("{ip}:{}", app.listen_port))
            .collect::<Vec<_>>()
            .join("  ·  ")
    };

    let pin_display = if app.show_pin {
        format_pin_spaced(&app.current_pin)
    } else {
        "• • •   • • •".to_string()
    };

    let (mode_badge_text, mode_badge_color) = match &app.wan_status {
        WanSignalingStatus::Connected => ("LAN + 公网在线", p.accent_green),
        WanSignalingStatus::Connecting => ("公网连接中", p.accent_amber),
        WanSignalingStatus::Disconnected(_) => ("公网重连中", p.accent_red),
        WanSignalingStatus::Disabled => ("局域网模式", p.accent_sky),
    };

    let logo = svg(svg::Handle::from_memory(APP_ICON_SVG))
        .width(Length::Fixed(32.0))
        .height(Length::Fixed(32.0));

    let mode_badge = container(
        row![
            status_dot(mode_badge_color, 6.0),
            text(mode_badge_text).size(11).font(theme::FONT_MEDIUM),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .padding([4, 10])
    .style(theme::badge_container(mode_badge_color));

    // Host availability toggle strip
    let host_dot_color = if app.host_enabled {
        p.accent_green
    } else {
        p.text_muted
    };
    let host_subtitle = if app.host_enabled {
        "开启后可接收局域网与公网连接"
    } else {
        "已暂停接收外部远程控制请求"
    };
    let host_toggle_strip = container(
        row![
            column![
                row![
                    status_dot(host_dot_color, 7.0),
                    text("允许本机被远程控制")
                        .size(13.5)
                        .font(theme::FONT_SEMIBOLD)
                        .color(p.text_primary),
                ]
                .spacing(7)
                .align_y(Alignment::Center),
                text(host_subtitle).size(11.5).color(p.text_muted),
            ]
            .spacing(3),
            Space::new().width(Length::Fill),
            toggler(app.host_enabled)
                .size(20.0)
                .style(theme::toggler_style)
                .on_toggle(Message::ToggleHostEnabled),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .padding([11, 13])
    .width(Length::Fill)
    .style(theme::inset_well_container);

    // Device ID card with instant copied feedback
    let id_copied = app.is_copied("device_id");
    let copy_id_btn = if id_copied {
        button(
            row![
                text("已复制").size(11.5).font(theme::FONT_MEDIUM),
                icons::icon(icons::CHECK, 13.0, p.accent_green),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        )
        .padding([4, 10])
        .style(theme::success_soft_button)
        .on_press(Message::CopyText {
            value: device_id.clone(),
            tag: "device_id",
            label: "设备码",
        })
    } else {
        button(
            row![
                icons::icon(icons::COPY, 12.5, p.text_secondary),
                text("复制").size(11.5),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        )
        .padding([4, 10])
        .style(theme::secondary_button)
        .on_press(Message::CopyText {
            value: device_id.clone(),
            tag: "device_id",
            label: "设备码",
        })
    };

    let device_id_card = container(
        column![
            text("本机设备码").size(11.5).color(p.text_muted),
            row![
                text(device_id)
                    .size(16.5)
                    .font(theme::FONT_MONO_BOLD)
                    .color(p.text_primary),
                Space::new().width(Length::Fill),
                copy_id_btn,
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            row![
                icons::icon(icons::WIFI, 12.5, p.text_muted),
                text(ips_text)
                    .size(11.5)
                    .font(theme::FONT_MONO)
                    .color(p.text_secondary),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        ]
        .spacing(7),
    )
    .padding(13)
    .width(Length::Fill)
    .style(theme::inset_well_container);

    // Hero 6-digit PIN card
    let pin_copied = app.is_copied("pin");
    let pin_color = if app.host_enabled {
        p.accent_sky
    } else {
        p.text_muted
    };
    let pin_header = if app.host_enabled {
        "临时 6 位连接码"
    } else {
        "临时 6 位连接码（已暂停）"
    };

    let pin_copy_btn = if pin_copied {
        button(
            row![
                icons::icon(icons::CHECK, 13.0, p.accent_green),
                text("已复制").size(12).font(theme::FONT_MEDIUM),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        )
        .padding([6, 10])
        .width(Length::Fill)
        .style(theme::success_soft_button)
        .on_press(Message::CopyText {
            value: app.current_pin.clone(),
            tag: "pin",
            label: "连接码",
        })
    } else {
        button(
            container(
                row![
                    icons::icon(icons::COPY, 13.0, p.text_secondary),
                    text("复制").size(12),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .center_x(Length::Fill),
        )
        .padding([6, 10])
        .width(Length::Fill)
        .style(theme::secondary_button)
        .on_press(Message::CopyText {
            value: app.current_pin.clone(),
            tag: "pin",
            label: "连接码",
        })
    };

    let pin_card = container(
        column![
            container(text(pin_header).size(12).color(p.text_secondary))
                .width(Length::Fill)
                .center_x(Length::Fill),
            container(
                text(pin_display)
                    .size(30)
                    .font(theme::FONT_MONO_BOLD)
                    .color(pin_color),
            )
            .padding([6, 0])
            .width(Length::Fill)
            .center_x(Length::Fill),
            row![
                button(
                    container(
                        row![
                            icons::icon(
                                if app.show_pin {
                                    icons::EYE_OFF
                                } else {
                                    icons::EYE
                                },
                                13.0,
                                p.text_secondary
                            ),
                            text(if app.show_pin { "隐藏" } else { "显示" }).size(12),
                        ]
                        .spacing(5)
                        .align_y(Alignment::Center),
                    )
                    .width(Length::Fill)
                    .center_x(Length::Fill),
                )
                .padding([6, 10])
                .width(Length::Fill)
                .style(theme::secondary_button)
                .on_press(Message::ToggleShowPin),
                button(
                    container(
                        row![
                            icons::icon(icons::REFRESH, 13.0, p.text_secondary),
                            text("刷新").size(12),
                        ]
                        .spacing(5)
                        .align_y(Alignment::Center),
                    )
                    .width(Length::Fill)
                    .center_x(Length::Fill),
                )
                .padding([6, 10])
                .width(Length::Fill)
                .style(theme::secondary_button)
                .on_press(Message::RotatePin),
                pin_copy_btn,
            ]
            .spacing(8),
        ]
        .spacing(8),
    )
    .padding(16)
    .width(Length::Fill)
    .style(theme::hero_card_container);

    let theme_icon = match app.config.theme_mode {
        ThemeMode::Dark => icons::MOON,
        ThemeMode::Light => icons::SUN,
        ThemeMode::System => icons::SUN_MOON,
    };
    let theme_tip = format!("外观主题：{}（点击切换）", app.config.theme_mode.label());
    let theme_toggle_btn = tooltip(
        button(icons::icon(theme_icon, 15.0, p.text_secondary))
            .padding([5, 6])
            .style(theme::ghost_button)
            .on_press(Message::CycleThemeMode),
        container(text(theme_tip).size(11.5).color(p.text_primary))
            .padding([5, 9])
            .style(theme::tooltip_container),
        Position::Bottom,
    )
    .gap(6);

    let mut col = column![
        row![
            logo,
            text("Entangle")
                .size(20)
                .font(theme::FONT_BOLD)
                .color(p.text_primary),
            Space::new().width(Length::Fill),
            theme_toggle_btn,
            mode_badge,
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        host_toggle_strip,
        device_id_card,
        pin_card,
    ]
    .spacing(12);

    // Built-in LAN Direct Web Client URL card
    if app.config.lan_web_enabled
        && let Some(primary_web_url) = app.host.lan_web_urls().into_iter().next()
    {
        let web_copied = app.is_copied("lan_web_url");
        let copy_web_btn = if web_copied {
            button(
                row![
                    text("已复制").size(11.5).font(theme::FONT_MEDIUM),
                    icons::icon(icons::CHECK, 12.5, p.accent_green),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 9])
            .style(theme::success_soft_button)
            .on_press(Message::CopyText {
                value: primary_web_url.clone(),
                tag: "lan_web_url",
                label: "局域网 Web 地址",
            })
        } else {
            button(
                row![
                    icons::icon(icons::COPY, 12.0, p.text_secondary),
                    text("复制").size(11.5),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 9])
            .style(theme::secondary_button)
            .on_press(Message::CopyText {
                value: primary_web_url.clone(),
                tag: "lan_web_url",
                label: "局域网 Web 地址",
            })
        };

        col = col.push(
            container(
                column![
                    row![
                        icons::icon(icons::GLOBE, 12.5, p.accent_sky),
                        text("局域网 Web 直连").size(11.5).color(p.text_muted),
                        Space::new().width(Length::Fill),
                        copy_web_btn,
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                    text(primary_web_url)
                        .size(12)
                        .font(theme::FONT_MONO)
                        .color(p.accent_sky),
                    text("同局域网浏览器访问，首次请信任本地 HTTPS 证书")
                        .size(10.5)
                        .color(p.text_muted),
                ]
                .spacing(5),
            )
            .padding(11)
            .width(Length::Fill)
            .style(theme::inset_well_container),
        );
    }

    // Active incoming controller alert (distinguishes desktop control vs headless file/terminal)
    if let Some(ctrl) = &app.active_controller {
        let is_headless = ctrl.session_mode == SessionMode::Headless;
        let (card_accent, card_icon, card_title, kick_label) = if is_headless {
            (
                p.accent_cyan,
                icons::FOLDER,
                "免画面文件/终端直连中",
                "立即断开连接",
            )
        } else {
            (
                p.accent_amber,
                icons::SHIELD_ALERT,
                "正在被远程控制",
                "立即断开控制",
            )
        };
        let mut active_col = column![
            row![
                icons::icon(card_icon, 15.0, card_accent),
                text(card_title)
                    .size(13)
                    .font(theme::FONT_SEMIBOLD)
                    .color(card_accent),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            text(format!("{} ({})", ctrl.device_name, os_label(ctrl.os)))
                .size(13)
                .font(theme::FONT_MEDIUM)
                .color(p.text_primary),
            row![
                text("来源:").size(11.5).color(p.text_secondary),
                text(ctrl.remote_addr.to_string())
                    .size(11.5)
                    .font(theme::FONT_MONO)
                    .color(p.text_secondary),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
            row![
                text("权限:").size(11.5).color(p.text_secondary),
                text(ctrl.permissions.summary_label())
                    .size(11.5)
                    .font(theme::FONT_MEDIUM)
                    .color(p.text_primary),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        ]
        .spacing(7);

        if app.host.active_session_supports_chat() {
            let unread = app.host_chat_state.unread;
            let chat_label = if unread > 0 {
                format!("会话聊天 ({unread} 条新消息)")
            } else {
                "打开会话聊天".to_string()
            };
            active_col = active_col.push(
                button(
                    container(
                        row![
                            icons::icon(icons::MESSAGE_CIRCLE, 13.0, p.accent_sky),
                            text(chat_label)
                                .size(12)
                                .font(theme::FONT_MEDIUM)
                                .color(p.text_primary),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    )
                    .width(Length::Fill)
                    .center_x(Length::Fill),
                )
                .padding([7, 12])
                .width(Length::Fill)
                .style(theme::secondary_button)
                .on_press(Message::HostChatOpen),
            );
        }

        active_col = active_col.push(
            button(
                container(
                    row![
                        icons::icon(icons::POWER, 13.0, Color::WHITE),
                        text(kick_label).size(12).font(theme::FONT_MEDIUM),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .center_x(Length::Fill),
            )
            .padding([7, 12])
            .width(Length::Fill)
            .style(theme::danger_button)
            .on_press(Message::KickActiveController),
        );

        col = col.push(
            container(active_col)
                .padding(13)
                .width(Length::Fill)
                .style(theme::alert_card_container(card_accent)),
        );
    }

    // Pending manual approval prompt with per-session granular permission toggles
    if let Some(req) = &app.pending_approval {
        let dp = app.approval_draft_perms;
        let perm_chip = |label: &'static str, enabled: bool, kind: PermissionKind| {
            button(
                text(label)
                    .size(11)
                    .font(if enabled {
                        theme::FONT_SEMIBOLD
                    } else {
                        theme::FONT_MEDIUM
                    }),
            )
            .padding([3, 7])
            .style(theme::chip_button(enabled))
            .on_press(Message::ToggleApprovalPermission(kind))
        };

        col = col.push(
            container(
                column![
                    row![
                        icons::icon(icons::SHIELD_ALERT, 15.0, p.accent_sky),
                        text("收到远程控制请求")
                            .size(13)
                            .font(theme::FONT_SEMIBOLD)
                            .color(p.accent_sky),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                    text(format!("{} ({})", req.device_name, req.remote_addr))
                        .size(12)
                        .color(p.text_primary),
                    column![
                        text("本次会话授权权限（点击开关）")
                            .size(11)
                            .color(p.text_muted),
                        row![
                            perm_chip("键鼠", dp.allow_input, PermissionKind::Input),
                            perm_chip("文件", dp.allow_file_transfer, PermissionKind::FileTransfer),
                            perm_chip("剪贴板", dp.allow_clipboard, PermissionKind::Clipboard),
                            perm_chip("音频", dp.allow_audio, PermissionKind::Audio),
                            perm_chip("终端", dp.allow_terminal, PermissionKind::Terminal),
                        ]
                        .spacing(5),
                    ]
                    .spacing(5),
                    row![
                        button(
                            container(text("允许").size(12).font(theme::FONT_MEDIUM))
                                .width(Length::Fill)
                                .center_x(Length::Fill),
                        )
                        .padding([6, 8])
                        .width(Length::Fill)
                        .style(theme::primary_button)
                        .on_press(Message::RespondApproval {
                            request_id: req.request_id,
                            allow: true,
                        }),
                        button(
                            container(text("仅观看").size(12).font(theme::FONT_MEDIUM))
                                .width(Length::Fill)
                                .center_x(Length::Fill),
                        )
                        .padding([6, 8])
                        .width(Length::Fill)
                        .style(theme::secondary_button)
                        .on_press(Message::RespondApprovalViewOnly(req.request_id)),
                        button(
                            container(text("拒绝").size(12).font(theme::FONT_MEDIUM))
                                .width(Length::Fill)
                                .center_x(Length::Fill),
                        )
                        .padding([6, 8])
                        .width(Length::Fill)
                        .style(theme::danger_ghost_button)
                        .on_press(Message::RespondApproval {
                            request_id: req.request_id,
                            allow: false,
                        }),
                    ]
                    .spacing(6),
                ]
                .spacing(8),
            )
            .padding(13)
            .width(Length::Fill)
            .style(theme::alert_card_container(p.accent_blue)),
        );
    }

    // System permission badges (especially important on macOS)
    if !app.permissions.all_granted() {
        let mut perm_col = column![
            row![
                icons::icon(icons::ALERT_TRIANGLE, 14.0, p.accent_amber),
                text("系统权限检查")
                    .size(13)
                    .font(theme::FONT_SEMIBOLD)
                    .color(p.accent_amber),
                Space::new().width(Length::Fill),
                button(
                    row![
                        icons::icon(icons::REFRESH, 11.5, p.text_secondary),
                        text("重检").size(11),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([3, 8])
                .style(theme::ghost_button)
                .on_press(Message::RefreshPermissions),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        ]
        .spacing(8);

        if !app.permissions.screen_recording {
            perm_col = perm_col.push(
                row![
                    status_dot(p.accent_red, 6.0),
                    text("屏幕录制未授权")
                        .size(12)
                        .color(p.text_primary),
                    Space::new().width(Length::Fill),
                    button(text("去授权").size(11))
                        .padding([3, 10])
                        .style(theme::secondary_button)
                        .on_press(Message::OpenScreenRecordingSettings),
                ]
                .spacing(7)
                .align_y(Alignment::Center),
            );
        }
        if !app.permissions.accessibility {
            perm_col = perm_col.push(
                row![
                    status_dot(p.accent_red, 6.0),
                    text("辅助功能(键鼠)未授权")
                        .size(12)
                        .color(p.text_primary),
                    Space::new().width(Length::Fill),
                    button(text("去授权").size(11))
                        .padding([3, 10])
                        .style(theme::secondary_button)
                        .on_press(Message::OpenAccessibilitySettings),
                ]
                .spacing(7)
                .align_y(Alignment::Center),
            );
        }

        #[cfg(target_os = "macos")]
        {
            perm_col = perm_col.push(
                text("更新版本后若已开启仍提示未授权，请在系统设置中点「-」移除旧项后重新添加并重启。")
                    .size(11)
                    .color(p.text_secondary),
            );
        }

        col = col.push(
            container(perm_col)
                .padding(13)
                .width(Length::Fill)
                .style(theme::alert_card_container(p.accent_amber)),
        );
    }

    container(
        scrollable(col)
            .direction(theme::slim_scrollbar())
            .style(theme::scrollable_style),
    )
    .width(Length::Fixed(348.0))
    .height(Length::Fill)
    .padding(16)
    .style(theme::sidebar_container)
    .into()
}

fn view_right_workspace(app: &EntangleApp) -> Element<'_, Message> {
    let p = app.palette();
    // Quick Direct Connect card
    let connect_btn_label = if app.connecting {
        "连接中..."
    } else {
        "连接远程桌面"
    };
    let mut connect_btn = button(
        row![
            icons::icon(icons::ZAP, 14.5, Color::WHITE),
            text(connect_btn_label).size(13.5).font(theme::FONT_SEMIBOLD),
        ]
        .spacing(7)
        .align_y(Alignment::Center),
    )
    .padding([10, 18])
    .style(theme::primary_button);
    if !app.connecting {
        connect_btn = connect_btn.on_press(Message::ConnectSubmitted);
    }

    let mut files_only_btn = button(
        row![
            icons::icon(icons::FOLDER, 13.0, p.accent_sky),
            text("仅传文件").size(12).font(theme::FONT_MEDIUM),
        ]
        .spacing(5)
        .align_y(Alignment::Center),
    )
    .padding([5, 11])
    .style(theme::secondary_button);
    let mut terminal_only_btn = button(
        row![
            icons::icon(icons::TERMINAL, 13.0, p.accent_cyan),
            text("远程终端").size(12).font(theme::FONT_MEDIUM),
        ]
        .spacing(5)
        .align_y(Alignment::Center),
    )
    .padding([5, 11])
    .style(theme::secondary_button);
    if !app.connecting {
        files_only_btn =
            files_only_btn.on_press(Message::ConnectWithIntent(ConnectIntent::FilesOnly));
        terminal_only_btn =
            terminal_only_btn.on_press(Message::ConnectWithIntent(ConnectIntent::TerminalOnly));
    }

    let connect_card = container(
        column![
            row![
                icons::icon(icons::LINK, 16.0, p.accent_sky),
                text("发起远程控制")
                    .size(15.5)
                    .font(theme::FONT_SEMIBOLD)
                    .color(p.text_primary),
                Space::new().width(Length::Fill),
                container(
                    text("P2P 直连 · WSS 中继")
                        .size(11)
                        .color(p.text_secondary),
                )
                .padding([3, 10])
                .style(theme::neutral_pill_container),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            row![
                text_input(
                    "输入 192.168.1.20:29480 或公网设备码 ENT-123-456-789",
                    &app.connect_addr
                )
                .on_input(Message::ConnectAddrChanged)
                .on_submit(Message::ConnectSubmitted)
                .size(13.5)
                .padding([10, 12])
                .style(theme::text_input_style)
                .width(Length::FillPortion(5)),
                text_input("6 位连接码或密码", &app.connect_pin)
                    .on_input(Message::ConnectPinChanged)
                    .on_submit(Message::ConnectSubmitted)
                    .secure(true)
                    .size(13.5)
                    .padding([10, 12])
                    .style(theme::text_input_style)
                    .width(Length::FillPortion(3)),
                connect_btn,
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            row![
                checkbox(app.remember_trust)
                    .label("认证后加入对方可信设备列表（下次免密直连）")
                    .size(16)
                    .text_size(12.5)
                    .spacing(8)
                    .style(theme::checkbox_style)
                    .on_toggle(Message::ToggleRememberTrust),
                Space::new().width(Length::Fill),
                text("免画面直连:")
                    .size(11.5)
                    .color(p.text_muted),
                tooltip(
                    files_only_btn,
                    container(
                        text("跳过屏幕采集与视频编码，直接打开双栏文件传输（零 GPU/画面开销）")
                            .size(11.5)
                            .color(p.text_primary),
                    )
                    .padding([5, 9])
                    .style(theme::tooltip_container),
                    Position::Bottom,
                )
                .gap(6),
                tooltip(
                    terminal_only_btn,
                    container(
                        text("免画面直连远端轻量 Shell 终端，便于快速运维排障")
                            .size(11.5)
                            .color(p.text_primary),
                    )
                    .padding([5, 9])
                    .style(theme::tooltip_container),
                    Position::Bottom,
                )
                .gap(6),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(12),
    )
    .padding(16)
    .width(Length::Fill)
    .style(theme::card_container);

    // Segmented Navigation Tabs inside recessed rail
    let tab_rail = container(
        row![
            tab_button(
                icons::BOOKMARK,
                "地址簿",
                Some(app.config.address_book.len()),
                HomeTab::AddressBook,
                app.home_tab,
                p,
            ),
            tab_button(
                icons::RADAR,
                "局域网",
                Some(app.discovered_peers.len()),
                HomeTab::LanDiscovery,
                app.home_tab,
                p,
            ),
            tab_button(
                icons::CLOCK,
                "最近",
                Some(app.config.recent_peers.len()),
                HomeTab::Recent,
                app.home_tab,
                p,
            ),
            tab_button(
                icons::SHIELD_CHECK,
                "可信",
                Some(app.config.trusted_devices.len()),
                HomeTab::Trusted,
                app.home_tab,
                p,
            ),
            tab_button(
                icons::SETTINGS,
                "设置",
                None,
                HomeTab::Settings,
                app.home_tab,
                p,
            ),
        ]
        .spacing(4)
        .align_y(Alignment::Center),
    )
    .padding(4)
    .style(theme::inset_well_container);

    let tab_content: Element<'_, Message> = match app.home_tab {
        HomeTab::AddressBook => view_address_book(app),
        HomeTab::LanDiscovery => view_discovered_list(app),
        HomeTab::Recent => view_recent_list(app),
        HomeTab::Trusted => view_trusted_list(app),
        HomeTab::Settings => view_settings(app),
    };

    let main_card = container(
        column![
            tab_rail,
            rule::horizontal(1).style(theme::rule_style),
            scrollable(tab_content)
                .direction(theme::slim_scrollbar())
                .style(theme::scrollable_style)
                .height(Length::Fill),
        ]
        .spacing(12)
        .height(Length::Fill),
    )
    .padding(16)
    .width(Length::Fill)
    .height(Length::Fill)
    .style(theme::card_container);

    // Group `connect_card` and optional banners into child 0 so `main_card` always
    // stays at a stable child index (1) and never loses its `scrollable` state.
    let mut top_col = column![connect_card].spacing(14);
    if let Some(upd) = &app.available_update
        && !app.update_banner_dismissed
    {
        let download_url = upd.asset_url.clone().unwrap_or_else(|| upd.html_url.clone());
        top_col = top_col.push(
            container(
                row![
                    icons::icon(icons::SPARKLES, 15.0, p.accent_green),
                    column![
                        text(format!("发现新版本 {}", upd.latest_tag))
                            .size(12.5)
                            .font(theme::FONT_SEMIBOLD)
                            .color(p.text_primary),
                        text(if upd.notes_summary.is_empty() {
                            "点击右侧按钮前往 GitHub Releases 获取最新版".to_string()
                        } else {
                            upd.notes_summary.clone()
                        })
                        .size(11.5)
                        .color(p.text_secondary),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    button(
                        row![
                            icons::icon(icons::DOWNLOAD, 12.0, Color::WHITE),
                            text("前往下载").size(11.5).font(theme::FONT_MEDIUM),
                        ]
                        .spacing(5)
                        .align_y(Alignment::Center),
                    )
                    .padding([5, 11])
                    .style(theme::primary_button)
                    .on_press(Message::OpenUpdateDownload(download_url)),
                    button(icons::icon(icons::CLOSE, 13.0, p.text_secondary))
                        .padding([3, 6])
                        .style(theme::ghost_button)
                        .on_press(Message::DismissUpdateBanner),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([9, 12])
            .width(Length::Fill)
            .style(theme::alert_card_container(p.accent_green)),
        );
    }
    if let Some(err) = &app.connect_error {
        top_col = top_col.push(
            container(
                row![
                    icons::icon(icons::ALERT_TRIANGLE, 15.0, p.accent_red),
                    text(err)
                        .size(12.5)
                        .color(p.text_error)
                        .width(Length::Fill),
                    button(icons::icon(icons::CLOSE, 13.0, p.text_secondary))
                        .padding([3, 6])
                        .style(theme::ghost_button)
                        .on_press(Message::DismissConnectError),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([10, 12])
            .width(Length::Fill)
            .style(theme::alert_card_container(p.accent_red)),
        );
    }
    column![top_col, main_card]
        .spacing(14)
        .height(Length::Fill)
        .into()
}

fn tab_button(
    svg_bytes: &'static [u8],
    label: &'static str,
    count: Option<usize>,
    tab: HomeTab,
    active: HomeTab,
    p: &'static UiPalette,
) -> Element<'static, Message> {
    let is_active = tab == active;
    let icon_color = if is_active {
        if p.is_dark {
            p.accent_sky
        } else {
            p.accent_blue_deep
        }
    } else {
        p.text_muted
    };

    let mut content = Row::new()
        .spacing(6)
        .align_y(Alignment::Center)
        .push(icons::icon(svg_bytes, 14.0, icon_color))
        .push(
            text(label)
                .size(13)
                .font(if is_active {
                    theme::FONT_SEMIBOLD
                } else {
                    theme::FONT_MEDIUM
                }),
        );

    if let Some(n) = count {
        content = content.push(
            container(text(n.to_string()).size(11).font(theme::FONT_MONO_BOLD))
                .padding([1, 6])
                .style(theme::count_chip_container(is_active)),
        );
    }

    button(content)
        .padding([7, 12])
        .style(theme::segmented_tab_button(is_active))
        .on_press(Message::SelectHomeTab(tab))
        .into()
}

fn view_address_book(app: &EntangleApp) -> Element<'_, Message> {
    let p = app.palette();
    let mut root = Column::new().spacing(10);

    // Top action bar: Add Device & Refresh Online Presence
    let header_bar = row![
        text("常用设备地址簿")
            .size(13.5)
            .font(theme::FONT_SEMIBOLD)
            .color(p.text_primary),
        Space::new().width(Length::Fill),
        button(
            row![
                icons::icon(icons::REFRESH, 12.0, p.text_secondary),
                text("刷新在线态").size(11.5),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        )
        .padding([5, 11])
        .style(theme::secondary_button)
        .on_press(Message::AddressBookRefreshPresence),
        button(
            row![
                icons::icon(icons::PLUS, 12.5, Color::WHITE),
                text("添加设备").size(11.5).font(theme::FONT_MEDIUM),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        )
        .padding([5, 12])
        .style(theme::primary_button)
        .on_press(Message::AddressBookStartAdd),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    root = root.push(header_bar);

    if let Some(editor) = &app.address_book_editor {
        root = root.push(view_address_book_editor(editor, p));
    }

    let entries = app.config.sorted_address_book();
    if entries.is_empty() {
        if app.address_book_editor.is_none() {
            root = root.push(view_empty_state(
                icons::BOOKMARK,
                "地址簿还是空的",
                "可点击右上角「添加设备」，或在局域网/最近连接/可信设备中一键收藏，支持实时在线状态显示与局域网 Wake-on-LAN 唤醒。",
                p,
            ));
        }
        return root.into();
    }

    for entry in entries {
        let presence = app.peer_online_state(entry.device_id.as_ref(), &entry.addr);
        let (presence_dot, presence_label) = match presence {
            PeerOnlineState::LanOnline => (p.accent_green, "局域网在线"),
            PeerOnlineState::WanOnline => (p.accent_green, "公网在线"),
            PeerOnlineState::Offline => (p.text_muted, "离线"),
            PeerOnlineState::Unknown => (p.text_muted, "未知"),
        };

        let mut title_row = row![
            status_dot(presence_dot, 7.5),
            text(&entry.alias)
                .size(14.5)
                .font(theme::FONT_SEMIBOLD)
                .color(p.text_primary),
            container(text(presence_label).size(10.5).font(theme::FONT_MEDIUM))
                .padding([2, 7])
                .style(theme::badge_container(presence_dot)),
        ]
        .spacing(7)
        .align_y(Alignment::Center);

        if !entry.group.is_empty() {
            title_row = title_row.push(
                container(text(&entry.group).size(10.5).font(theme::FONT_MEDIUM))
                    .padding([2, 7])
                    .style(theme::badge_container(p.accent_indigo)),
            );
        }
        if entry.pinned {
            title_row = title_row.push(icons::icon(icons::PIN, 12.0, p.accent_amber));
        }

        let mut meta_parts = Vec::new();
        if let Some(id) = &entry.device_id {
            meta_parts.push(id.as_str().to_string());
        }
        if !entry.addr.is_empty()
            && entry
                .device_id
                .as_ref()
                .is_none_or(|id| id.as_str() != entry.addr)
        {
            meta_parts.push(entry.addr.clone());
        }
        if let Some(mac) = &entry.mac_address {
            meta_parts.push(format!("MAC {mac}"));
        }
        let meta_line = meta_parts.join("  ·  ");

        let mut info_col = column![title_row].spacing(4);
        if !meta_line.is_empty() {
            info_col = info_col.push(
                text(meta_line)
                    .size(11.5)
                    .font(theme::FONT_MONO)
                    .color(p.text_secondary),
            );
        }
        if !entry.note.is_empty() {
            info_col = info_col.push(text(&entry.note).size(11.5).color(p.text_muted));
        }

        let mut actions = Row::new().spacing(6).align_y(Alignment::Center);

        if let Some(mac) = &entry.mac_address {
            actions = actions.push(
                button(
                    row![
                        icons::icon(icons::POWER, 12.0, p.accent_amber),
                        text("唤醒").size(11.5).font(theme::FONT_MEDIUM),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([6, 10])
                .style(theme::secondary_button)
                .on_press(Message::WakeOnLanSend {
                    name: entry.alias.clone(),
                    mac: mac.clone(),
                    broadcast: entry.broadcast_addr.clone(),
                }),
            );
        }

        let connect_style = if matches!(
            presence,
            PeerOnlineState::LanOnline | PeerOnlineState::WanOnline
        ) {
            theme::primary_button
        } else {
            theme::secondary_button
        };
        actions = actions.push(
            tooltip(
                button(
                    row![
                        icons::icon(icons::FOLDER, 12.0, p.accent_sky),
                        text("仅传文件").size(11.5).font(theme::FONT_MEDIUM),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([6, 9])
                .style(theme::secondary_button)
                .on_press(Message::AddressBookConnectWithIntent(
                    entry.id.clone(),
                    ConnectIntent::FilesOnly,
                )),
                container(
                    text("免画面直连文件管理器（零视频开销）")
                        .size(11.5)
                        .color(p.text_primary),
                )
                .padding([5, 9])
                .style(theme::tooltip_container),
                Position::Top,
            )
            .gap(5),
        );

        actions = actions.push(
            tooltip(
                button(icons::icon(icons::TERMINAL, 12.5, p.accent_cyan))
                    .padding([6, 8])
                    .style(theme::secondary_button)
                    .on_press(Message::AddressBookConnectWithIntent(
                        entry.id.clone(),
                        ConnectIntent::TerminalOnly,
                    )),
                container(
                    text("免画面直连轻量远程终端")
                        .size(11.5)
                        .color(p.text_primary),
                )
                .padding([5, 9])
                .style(theme::tooltip_container),
                Position::Top,
            )
            .gap(5),
        );

        actions = actions.push(
            button(text("直连").size(12).font(theme::FONT_MEDIUM))
                .padding([6, 13])
                .style(connect_style)
                .on_press(Message::AddressBookConnect(entry.id.clone())),
        );

        actions = actions.push(
            button(icons::icon(
                icons::PIN,
                12.5,
                if entry.pinned {
                    p.accent_amber
                } else {
                    p.text_muted
                },
            ))
            .padding([6, 7])
            .style(theme::ghost_button)
            .on_press(Message::AddressBookTogglePin(entry.id.clone())),
        );

        actions = actions.push(
            button(icons::icon(icons::EDIT, 12.5, p.text_secondary))
                .padding([6, 7])
                .style(theme::ghost_button)
                .on_press(Message::AddressBookStartEdit(entry.id.clone())),
        );

        actions = actions.push(
            button(icons::icon(icons::TRASH, 12.5, p.text_danger_ghost))
                .padding([6, 7])
                .style(theme::danger_ghost_button)
                .on_press(Message::AddressBookDelete(entry.id.clone())),
        );

        root = root.push(
            container(
                row![
                    os_avatar(entry.os, p),
                    info_col,
                    Space::new().width(Length::Fill),
                    actions,
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .padding([12, 14])
            .width(Length::Fill)
            .style(theme::item_container),
        );
    }

    root.into()
}

fn view_address_book_editor<'a>(
    ed: &'a AddressBookEditor,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let title = if ed.editing_id.is_some() {
        "编辑地址簿设备"
    } else {
        "添加设备到地址簿"
    };
    container(
        column![
            text(title)
                .size(13)
                .font(theme::FONT_SEMIBOLD)
                .color(p.accent_sky),
            row![
                text_input("设备别名（必填，如：办公室主机）", &ed.alias)
                    .on_input(Message::AddressBookFormAliasChanged)
                    .size(12.5)
                    .padding([7, 10])
                    .style(theme::text_input_style)
                    .width(Length::FillPortion(2)),
                text_input("分组（可选，如：办公 / 家里）", &ed.group)
                    .on_input(Message::AddressBookFormGroupChanged)
                    .size(12.5)
                    .padding([7, 10])
                    .style(theme::text_input_style)
                    .width(Length::FillPortion(1)),
            ]
            .spacing(8),
            row![
                text_input("公网设备码（可选，ENT-XXX-XXX-XXX）", &ed.device_id)
                    .on_input(Message::AddressBookFormDeviceIdChanged)
                    .font(theme::FONT_MONO)
                    .size(12)
                    .padding([7, 10])
                    .style(theme::text_input_style)
                    .width(Length::FillPortion(1)),
                text_input("局域网地址（可选，192.168.1.20:29480）", &ed.addr)
                    .on_input(Message::AddressBookFormAddrChanged)
                    .font(theme::FONT_MONO)
                    .size(12)
                    .padding([7, 10])
                    .style(theme::text_input_style)
                    .width(Length::FillPortion(1)),
            ]
            .spacing(8),
            row![
                text_input("MAC 地址（WoL 唤醒用，AA:BB:CC:DD:EE:FF）", &ed.mac_address)
                    .on_input(Message::AddressBookFormMacChanged)
                    .font(theme::FONT_MONO)
                    .size(12)
                    .padding([7, 10])
                    .style(theme::text_input_style)
                    .width(Length::FillPortion(1)),
                text_input("广播地址（可选，默认 255.255.255.255）", &ed.broadcast_addr)
                    .on_input(Message::AddressBookFormBroadcastChanged)
                    .font(theme::FONT_MONO)
                    .size(12)
                    .padding([7, 10])
                    .style(theme::text_input_style)
                    .width(Length::FillPortion(1)),
            ]
            .spacing(8),
            row![
                text_input("备注（可选）", &ed.note)
                    .on_input(Message::AddressBookFormNoteChanged)
                    .on_submit(Message::AddressBookFormSave)
                    .size(12)
                    .padding([7, 10])
                    .style(theme::text_input_style)
                    .width(Length::Fill),
                button(text("保存").size(12).font(theme::FONT_SEMIBOLD))
                    .padding([7, 16])
                    .style(theme::primary_button)
                    .on_press(Message::AddressBookFormSave),
                button(text("取消").size(12))
                    .padding([7, 12])
                    .style(theme::secondary_button)
                    .on_press(Message::AddressBookFormCancel),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(8),
    )
    .padding(12)
    .width(Length::Fill)
    .style(theme::alert_card_container(p.accent_blue))
    .into()
}

fn view_discovered_list(app: &EntangleApp) -> Element<'_, Message> {
    let p = app.palette();
    let header_bar = row![
        text("局域网设备")
            .size(13.5)
            .font(theme::FONT_SEMIBOLD)
            .color(p.text_primary),
        Space::new().width(Length::Fill),
        button(
            row![
                icons::icon(icons::REFRESH, 12.0, p.text_secondary),
                text("刷新").size(11.5),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        )
        .padding([5, 11])
        .style(theme::secondary_button)
        .on_press(Message::LanRefreshDiscovery),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let mut root = Column::new().spacing(10).push(header_bar);

    if app.discovered_peers.is_empty() {
        let scanning_empty = container(
            column![
                icons::radar_scanner(app.radar_angle, 116.0, p.is_dark),
                text("正在扫描局域网设备...")
                    .size(15.0)
                    .font(theme::FONT_SEMIBOLD)
                    .color(p.text_primary),
                text("同一局域网下运行 Computer Entangle 的电脑将自动出现在此，也可在上方直接输入 IP:端口 或公网设备码连接。")
                    .size(12.5)
                    .color(p.text_muted)
                    .align_x(Alignment::Center),
            ]
            .spacing(12)
            .max_width(420.0)
            .align_x(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([36, 24])
        .center_x(Length::Fill);

        return root.push(scanning_empty).into();
    }

    for (idx, peer) in app.discovered_peers.iter().enumerate() {
        let is_selected = app.selected_peer_id.as_ref() == Some(&peer.device_id);
        let btn_style = if idx == 0 || is_selected {
            theme::primary_button
        } else {
            theme::secondary_button
        };
        let card = container(
            Row::new()
                .spacing(12)
                .align_y(Alignment::Center)
                .push(os_avatar(peer.os, p))
                .push(
                    column![
                        row![
                            text(&peer.name)
                                .size(14.5)
                                .font(theme::FONT_SEMIBOLD)
                                .color(p.text_primary),
                            container(text(os_label(peer.os)).size(11).font(theme::FONT_MEDIUM))
                                .padding([2, 8])
                                .style(theme::badge_container(p.accent_green)),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                        text(format!("{}  ·  {}", peer.device_id, peer.addr))
                            .size(12)
                            .font(theme::FONT_MONO)
                            .color(p.text_secondary),
                    ]
                    .spacing(4),
                )
                .push(Space::new().width(Length::Fill))
                .push(
                    button(
                        row![
                            icons::icon(icons::BOOKMARK, 12.0, p.text_secondary),
                            text("收藏").size(12),
                        ]
                        .spacing(4)
                        .align_y(Alignment::Center),
                    )
                    .padding([7, 11])
                    .style(theme::secondary_button)
                    .on_press(Message::AddressBookSaveFromDiscovered(peer.clone())),
                )
                .push(
                    tooltip(
                        button(
                            row![
                                icons::icon(icons::FOLDER, 12.0, p.accent_sky),
                                text("仅传文件").size(12),
                            ]
                            .spacing(4)
                            .align_y(Alignment::Center),
                        )
                        .padding([7, 10])
                        .style(theme::secondary_button)
                        .on_press(Message::LanQuickConnect {
                            peer: peer.clone(),
                            intent: ConnectIntent::FilesOnly,
                        }),
                        container(
                            text("免画面直连文件传输")
                                .size(11.5)
                                .color(p.text_primary),
                        )
                        .padding([5, 9])
                        .style(theme::tooltip_container),
                        Position::Top,
                    )
                    .gap(5),
                )
                .push(
                    tooltip(
                        button(icons::icon(icons::TERMINAL, 13.0, p.accent_cyan))
                            .padding([7, 9])
                            .style(theme::secondary_button)
                            .on_press(Message::LanQuickConnect {
                                peer: peer.clone(),
                                intent: ConnectIntent::TerminalOnly,
                            }),
                        container(
                            text("免画面直连远程终端")
                                .size(11.5)
                                .color(p.text_primary),
                        )
                        .padding([5, 9])
                        .style(theme::tooltip_container),
                        Position::Top,
                    )
                    .gap(5),
                )
                .push(
                    button(text("连接").size(12.5).font(theme::FONT_MEDIUM))
                        .padding([7, 16])
                        .style(btn_style)
                        .on_press(Message::SelectDiscoveredPeer(peer.clone())),
                ),
        )
        .padding([12, 14])
        .width(Length::Fill)
        .style(theme::item_container);
        root = root.push(card);
    }
    root.into()
}

fn view_recent_list(app: &EntangleApp) -> Element<'_, Message> {
    let p = app.palette();
    if app.config.recent_peers.is_empty() {
        return view_empty_state(
            icons::CLOCK,
            "暂无历史连接记录",
            "成功发起过远程控制的目标设备将记录在这里，方便下次一键填入地址快速重连。",
            p,
        );
    }
    let mut list = Column::new().spacing(10);
    for peer in &app.config.recent_peers {
        let rel_time = format_relative_time(peer.last_connected_unix_secs);
        let mut subtitle_row = Row::new()
            .spacing(6)
            .align_y(Alignment::Center)
            .push(
                text(&peer.addr)
                    .size(12)
                    .font(theme::FONT_MONO)
                    .color(p.text_secondary),
            );
        if !rel_time.is_empty() {
            subtitle_row = subtitle_row
                .push(text("·").size(12).color(p.text_muted))
                .push(text(rel_time).size(12).color(p.text_muted));
        }
        let mut actions = Row::new().spacing(6).align_y(Alignment::Center);
        if let Some(mac) = &peer.mac_address {
            actions = actions.push(
                button(
                    row![
                        icons::icon(icons::POWER, 12.0, p.accent_amber),
                        text("唤醒").size(11.5),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([7, 10])
                .style(theme::secondary_button)
                .on_press(Message::WakeOnLanSend {
                    name: peer.name.clone(),
                    mac: mac.clone(),
                    broadcast: None,
                }),
            );
        }
        actions = actions
            .push(
                button(
                    row![
                        icons::icon(icons::BOOKMARK, 12.0, p.text_secondary),
                        text("收藏").size(11.5),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([7, 10])
                .style(theme::secondary_button)
                .on_press(Message::AddressBookSaveFromRecent(peer.clone())),
            )
            .push(
                button(text("填入地址").size(12).font(theme::FONT_MEDIUM))
                    .padding([7, 14])
                    .style(theme::secondary_button)
                    .on_press(Message::SelectRecentAddr(peer.addr.clone())),
            );

        list = list.push(
            container(
                row![
                    os_avatar(peer.os, p),
                    column![
                        row![
                            text(&peer.name)
                                .size(14.5)
                                .font(theme::FONT_SEMIBOLD)
                                .color(p.text_primary),
                            container(text(os_label(peer.os)).size(11))
                                .padding([2, 8])
                                .style(theme::neutral_pill_container),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                        subtitle_row,
                    ]
                    .spacing(4),
                    Space::new().width(Length::Fill),
                    actions,
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .padding([12, 14])
            .width(Length::Fill)
            .style(theme::item_container),
        );
    }
    list.into()
}

fn view_trusted_list(app: &EntangleApp) -> Element<'_, Message> {
    let p = app.palette();
    if app.config.trusted_devices.is_empty() {
        return view_empty_state(
            icons::SHIELD_CHECK,
            "暂无可信设备",
            "首次连接并勾选「加入对方可信设备列表」后，该设备可通过 Ed25519 公钥直接免密认证连接。",
            p,
        );
    }
    let mut list = Column::new().spacing(10);
    for dev in &app.config.trusted_devices {
        let presence = app.peer_online_state(Some(&dev.device_id), "");
        let dot_color = match presence {
            PeerOnlineState::LanOnline | PeerOnlineState::WanOnline => p.accent_green,
            PeerOnlineState::Offline | PeerOnlineState::Unknown => p.text_muted,
        };
        let dev_id = dev.device_id.clone();
        let perms = dev.permissions;
        let perm_toggle = |label: &'static str, enabled: bool, kind: PermissionKind| {
            let id = dev_id.clone();
            button(
                text(label)
                    .size(11)
                    .font(if enabled {
                        theme::FONT_SEMIBOLD
                    } else {
                        theme::FONT_MEDIUM
                    }),
            )
            .padding([3, 8])
            .style(theme::chip_button(enabled))
            .on_press(Message::ToggleTrustedDevicePermission {
                device_id: id,
                kind,
            })
        };

        list = list.push(
            container(
                column![
                    row![
                        os_avatar(dev.os, p),
                        column![
                            row![
                                status_dot(dot_color, 7.0),
                                text(&dev.name)
                                    .size(14.5)
                                    .font(theme::FONT_SEMIBOLD)
                                    .color(p.text_primary),
                                container(text(os_label(dev.os)).size(11))
                                    .padding([2, 8])
                                    .style(theme::badge_container(p.accent_sky)),
                            ]
                            .spacing(8)
                            .align_y(Alignment::Center),
                            text(dev.device_id.as_str())
                                .size(12)
                                .font(theme::FONT_MONO)
                                .color(p.text_secondary),
                        ]
                        .spacing(4),
                        Space::new().width(Length::Fill),
                        button(text("复制公钥").size(12))
                            .padding([6, 11])
                            .style(theme::secondary_button)
                            .on_press(Message::CopyText {
                                value: dev.public_key_hex.clone(),
                                tag: "system-service-public-key",
                                label: "设备公钥",
                            }),
                        button(
                            row![
                                icons::icon(icons::BOOKMARK, 12.0, p.text_secondary),
                                text("收藏").size(12),
                            ]
                            .spacing(4)
                            .align_y(Alignment::Center),
                        )
                        .padding([6, 11])
                        .style(theme::secondary_button)
                        .on_press(Message::AddressBookSaveFromTrusted(dev.clone())),
                        button(
                            row![
                                icons::icon(icons::TRASH, 13.0, p.text_danger_ghost),
                                text("移除").size(12).font(theme::FONT_MEDIUM),
                            ]
                            .spacing(5)
                            .align_y(Alignment::Center),
                        )
                        .padding([6, 12])
                        .style(theme::danger_ghost_button)
                        .on_press(Message::RevokeTrustedDevice(dev.device_id.clone())),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center),
                    row![
                        text("免密接入权限:")
                            .size(11.5)
                            .color(p.text_muted),
                        perm_toggle("键鼠控制", perms.allow_input, PermissionKind::Input),
                        perm_toggle("文件传输", perms.allow_file_transfer, PermissionKind::FileTransfer),
                        perm_toggle("剪贴板", perms.allow_clipboard, PermissionKind::Clipboard),
                        perm_toggle("远程音频", perms.allow_audio, PermissionKind::Audio),
                        perm_toggle("远程终端", perms.allow_terminal, PermissionKind::Terminal),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                ]
                .spacing(9),
            )
            .padding([12, 14])
            .width(Length::Fill)
            .style(theme::item_container),
        );
    }
    list.into()
}

fn view_empty_state<'a>(
    svg_bytes: &'static [u8],
    title: &'static str,
    subtitle: &'static str,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    container(
        column![
            container(icons::icon(svg_bytes, 22.0, p.accent_sky))
                .center_x(Length::Fixed(48.0))
                .center_y(Length::Fixed(48.0))
                .style(theme::empty_icon_container),
            text(title)
                .size(14.5)
                .font(theme::FONT_SEMIBOLD)
                .color(p.text_primary),
            text(subtitle)
                .size(12.5)
                .color(p.text_muted)
                .align_x(Alignment::Center),
        ]
        .spacing(10)
        .max_width(420.0)
        .align_x(Alignment::Center),
    )
    .width(Length::Fill)
    .padding([48, 24])
    .center_x(Length::Fill)
    .into()
}

fn os_avatar<'a>(os: OsKind, p: &'static UiPalette) -> Element<'a, Message> {
    let (svg_bytes, color) = match os {
        OsKind::MacOs => (icons::LAPTOP, p.accent_cyan),
        OsKind::Windows => (icons::MONITOR, p.accent_blue_light),
        OsKind::Linux => (icons::TERMINAL, p.accent_indigo),
        OsKind::Other => (icons::MONITOR, p.text_secondary),
    };
    container(icons::icon(svg_bytes, 19.0, color))
        .width(Length::Fixed(38.0))
        .height(Length::Fixed(38.0))
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(theme::os_avatar_container(color))
        .into()
}

fn status_dot<'a>(color: Color, size: f32) -> Element<'a, Message> {
    container(Space::new())
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(theme::status_dot_container(color))
        .into()
}

fn format_pin_spaced(pin: &str) -> String {
    if pin.len() == 6 && pin.is_ascii() {
        format!("{}  {}", &pin[..3], &pin[3..])
    } else {
        pin.to_string()
    }
}

fn format_relative_time(unix_secs: u64) -> String {
    if unix_secs == 0 {
        return String::new();
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let diff = now.saturating_sub(unix_secs);
    if diff < 60 {
        "刚刚".into()
    } else if diff < 3600 {
        format!("{} 分钟前", diff / 60)
    } else if diff < 86_400 {
        format!("{} 小时前", diff / 3600)
    } else {
        format!("{} 天前", diff / 86_400)
    }
}

pub fn os_label(os: OsKind) -> &'static str {
    match os {
        OsKind::MacOs => "macOS",
        OsKind::Windows => "Windows",
        OsKind::Linux => "Linux",
        OsKind::Other => "Other",
    }
}
