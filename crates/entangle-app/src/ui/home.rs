use entangle_proto::OsKind;
use entangle_transport::WanSignalingStatus;
use iced::widget::{
    Column, Row, Space, button, checkbox, column, container, row, scrollable, svg, text,
    text_input, toggler,
};
use iced::{Alignment, Element, Length};

use crate::app::EntangleApp;
use crate::message::{HomeTab, Message};
use crate::ui::settings::view_settings;
use crate::ui::theme;

const APP_ICON_SVG: &[u8] = include_bytes!("../../../../assets/icon.svg");

pub fn view_home(app: &EntangleApp) -> Element<'_, Message> {
    let left_panel = view_local_host_panel(app);
    let right_panel = view_right_workspace(app);

    let body = row![left_panel, right_panel]
        .spacing(16)
        .padding(16)
        .height(Length::Fill);

    container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::root_container)
        .into()
}

fn view_local_host_panel(app: &EntangleApp) -> Element<'_, Message> {
    let device_id = app.identity.device_id().as_str().to_string();
    let ips_text = if app.local_ips.is_empty() {
        format!("127.0.0.1:{}", app.listen_port)
    } else {
        app.local_ips
            .iter()
            .map(|ip| format!("{ip}:{}", app.listen_port))
            .collect::<Vec<_>>()
            .join("  |  ")
    };

    let pin_display = if app.show_pin {
        app.current_pin.clone()
    } else {
        "• • • • • •".to_string()
    };

    let (mode_badge_text, mode_badge_color) = match &app.wan_status {
        WanSignalingStatus::Connected => ("LAN + 公网在线", theme::ACCENT_GREEN),
        WanSignalingStatus::Connecting => ("公网连接中", theme::ACCENT_AMBER),
        WanSignalingStatus::Disconnected(_) => ("公网重连中", theme::ACCENT_RED),
        WanSignalingStatus::Disabled => ("局域网模式", theme::ACCENT_BLUE),
    };

    let logo = svg(svg::Handle::from_memory(APP_ICON_SVG))
        .width(Length::Fixed(28.0))
        .height(Length::Fixed(28.0));

    let mut col = column![
        row![
            logo,
            text("Entangle").size(19).color(theme::TEXT_PRIMARY),
            Space::new().width(Length::Fill),
            container(text(mode_badge_text).size(11))
                .padding([3, 8])
                .style(theme::badge_container(mode_badge_color)),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        text("本机被控信息").size(13).color(theme::TEXT_MUTED),
        // Device ID card
        container(
            column![
                text("本机设备码").size(12).color(theme::TEXT_MUTED),
                row![
                    text(device_id.clone()).size(18).color(theme::TEXT_PRIMARY),
                    Space::new().width(Length::Fill),
                    button(text("复制").size(12))
                        .padding([4, 10])
                        .style(theme::secondary_button)
                        .on_press(Message::CopyText(device_id)),
                ]
                .align_y(Alignment::Center),
                text(format!("局域网地址: {ips_text}"))
                    .size(12)
                    .color(theme::TEXT_MUTED),
            ]
            .spacing(6)
        )
        .padding(12)
        .width(Length::Fill)
        .style(theme::item_container),
        // Host toggle
        row![
            text("允许本机被远程控制").size(14),
            Space::new().width(Length::Fill),
            toggler(app.host_enabled).on_toggle(Message::ToggleHostEnabled),
        ]
        .align_y(Alignment::Center),
        // Temporary 6-digit PIN card
        container(
            column![
                text("临时 6 位连接码").size(12).color(theme::TEXT_MUTED),
                row![
                    text(pin_display).size(24).color(theme::ACCENT_GREEN),
                    Space::new().width(Length::Fill),
                ],
                row![
                    button(text(if app.show_pin { "隐藏" } else { "显示" }).size(12))
                        .padding([5, 10])
                        .style(theme::secondary_button)
                        .on_press(Message::ToggleShowPin),
                    button(text("刷新").size(12))
                        .padding([5, 10])
                        .style(theme::secondary_button)
                        .on_press(Message::RotatePin),
                    button(text("复制").size(12))
                        .padding([5, 10])
                        .style(theme::secondary_button)
                        .on_press(Message::CopyText(app.current_pin.clone())),
                ]
                .spacing(8),
            ]
            .spacing(8)
        )
        .padding(12)
        .width(Length::Fill)
        .style(theme::item_container),
    ]
    .spacing(12);

    // Active incoming controller alert
    if let Some(ctrl) = &app.active_controller {
        col = col.push(
            container(
                column![
                    text("正在被远程控制").size(13).color(theme::ACCENT_AMBER),
                    text(format!("{} ({})", ctrl.device_name, os_label(ctrl.os))).size(13),
                    text(format!("来源: {}", ctrl.remote_addr))
                        .size(12)
                        .color(theme::TEXT_MUTED),
                    button(text("立即断开控制").size(12))
                        .padding([6, 12])
                        .style(theme::danger_button)
                        .on_press(Message::KickActiveController),
                ]
                .spacing(6),
            )
            .padding(12)
            .width(Length::Fill)
            .style(theme::badge_container(theme::ACCENT_AMBER)),
        );
    }

    // Pending manual approval prompt
    if let Some(req) = &app.pending_approval {
        col = col.push(
            container(
                column![
                    text("收到远程控制请求").size(13).color(theme::ACCENT_BLUE),
                    text(format!("{} ({})", req.device_name, req.remote_addr)).size(12),
                    row![
                        button(text("允许").size(12))
                            .padding([6, 14])
                            .style(theme::primary_button)
                            .on_press(Message::RespondApproval {
                                request_id: req.request_id,
                                allow: true,
                            }),
                        button(text("拒绝").size(12))
                            .padding([6, 14])
                            .style(theme::danger_button)
                            .on_press(Message::RespondApproval {
                                request_id: req.request_id,
                                allow: false,
                            }),
                    ]
                    .spacing(8),
                ]
                .spacing(8),
            )
            .padding(12)
            .width(Length::Fill)
            .style(theme::item_container),
        );
    }

    // System permission badges (especially important on macOS)
    if !app.permissions.all_granted() {
        let mut perm_col = column![
            row![
                text("系统权限检查").size(13).color(theme::ACCENT_AMBER),
                Space::new().width(Length::Fill),
                button(text("重新检测").size(11))
                    .padding([3, 8])
                    .style(theme::secondary_button)
                    .on_press(Message::RefreshPermissions),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(6);

        if !app.permissions.screen_recording {
            perm_col = perm_col.push(
                row![
                    text("屏幕录制: 未授权").size(12).color(theme::ACCENT_RED),
                    Space::new().width(Length::Fill),
                    button(text("去授权").size(11))
                        .padding([3, 8])
                        .style(theme::secondary_button)
                        .on_press(Message::OpenScreenRecordingSettings),
                ]
                .align_y(Alignment::Center),
            );
        }
        if !app.permissions.accessibility {
            perm_col = perm_col.push(
                row![
                    text("辅助功能(键鼠): 未授权").size(12).color(theme::ACCENT_RED),
                    Space::new().width(Length::Fill),
                    button(text("去授权").size(11))
                        .padding([3, 8])
                        .style(theme::secondary_button)
                        .on_press(Message::OpenAccessibilitySettings),
                ]
                .align_y(Alignment::Center),
            );
        }

        col = col.push(
            container(perm_col)
                .padding(12)
                .width(Length::Fill)
                .style(theme::item_container),
        );
    }

    if let Some(note) = &app.status_banner {
        col = col.push(
            container(text(note).size(12).color(theme::TEXT_MUTED))
                .padding([6, 10])
                .width(Length::Fill)
                .style(theme::item_container),
        );
    }

    container(scrollable(col))
        .width(Length::Fixed(330.0))
        .height(Length::Fill)
        .padding(16)
        .style(theme::card_container)
        .into()
}

fn view_right_workspace(app: &EntangleApp) -> Element<'_, Message> {
    // Quick Direct Connect bar
    let connect_btn_label = if app.connecting {
        "连接中..."
    } else {
        "连接远程桌面"
    };
    let mut connect_btn = button(text(connect_btn_label).size(14))
        .padding([10, 18])
        .style(theme::primary_button);
    if !app.connecting {
        connect_btn = connect_btn.on_press(Message::ConnectSubmitted);
    }

    let connect_card = container(
        column![
            text("发起远程控制（局域网 IP 或 公网设备码）").size(15),
            row![
                text_input(
                    "输入 192.168.1.20:29480 或公网设备码 ENT-123-456-789",
                    &app.connect_addr
                )
                .on_input(Message::ConnectAddrChanged)
                .on_submit(Message::ConnectSubmitted)
                .padding(10)
                .width(Length::FillPortion(3)),
                text_input("6 位连接码或密码（已信任设备可留空）", &app.connect_pin)
                    .on_input(Message::ConnectPinChanged)
                    .on_submit(Message::ConnectSubmitted)
                    .secure(true)
                    .padding(10)
                    .width(Length::FillPortion(2)),
                connect_btn,
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            row![
                checkbox(app.remember_trust)
                    .label("认证后加入对方可信设备列表（下次免密直连）")
                    .on_toggle(Message::ToggleRememberTrust),
                Space::new().width(Length::Fill),
                text("公网连接自动并发尝试 P2P UDP 打洞 + Cloudflare WSS 加密中继")
                    .size(12)
                    .color(theme::TEXT_MUTED),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(10),
    )
    .padding(16)
    .width(Length::Fill)
    .style(theme::card_container);

    // Navigation Tabs
    let tab_bar = row![
        tab_button(
            format!("局域网发现 ({})", app.discovered_peers.len()),
            HomeTab::LanDiscovery,
            app.home_tab,
        ),
        tab_button(
            format!("最近连接 ({})", app.config.recent_peers.len()),
            HomeTab::Recent,
            app.home_tab,
        ),
        tab_button(
            format!("可信设备 ({})", app.config.trusted_devices.len()),
            HomeTab::Trusted,
            app.home_tab,
        ),
        tab_button("设置与安全".to_string(), HomeTab::Settings, app.home_tab),
    ]
    .spacing(8);

    let tab_content: Element<'_, Message> = match app.home_tab {
        HomeTab::LanDiscovery => view_discovered_list(app),
        HomeTab::Recent => view_recent_list(app),
        HomeTab::Trusted => view_trusted_list(app),
        HomeTab::Settings => view_settings(app),
    };

    let main_card = container(
        column![tab_bar, scrollable(tab_content).height(Length::Fill)]
            .spacing(14)
            .height(Length::Fill),
    )
    .padding(16)
    .width(Length::Fill)
    .height(Length::Fill)
    .style(theme::card_container);

    let mut right_col = column![connect_card].spacing(14).height(Length::Fill);
    if let Some(err) = &app.connect_error {
        right_col = right_col.push(
            container(text(err).size(13).color(theme::ACCENT_RED))
                .padding([8, 12])
                .width(Length::Fill)
                .style(theme::badge_container(theme::ACCENT_RED)),
        );
    }
    right_col = right_col.push(main_card);
    right_col.into()
}

fn tab_button(label: String, tab: HomeTab, active: HomeTab) -> Element<'static, Message> {
    let style = if tab == active {
        theme::active_tab_button
    } else {
        theme::secondary_button
    };
    button(text(label).size(13))
        .padding([7, 14])
        .style(style)
        .on_press(Message::SelectHomeTab(tab))
        .into()
}

fn view_discovered_list(app: &EntangleApp) -> Element<'_, Message> {
    if app.discovered_peers.is_empty() {
        return container(
            column![
                text("正在通过 mDNS 扫描局域网中的 Computer Entangle 设备...")
                    .size(14)
                    .color(theme::TEXT_MUTED),
                text("你也可以直接在上方输入另一台电脑的 局域网IP:端口（默认 29480）发起直连。")
                    .size(12)
                    .color(theme::TEXT_MUTED),
            ]
            .spacing(6),
        )
        .padding(24)
        .into();
    }

    let mut list = Column::new().spacing(10);
    for peer in &app.discovered_peers {
        let card = container(
            Row::new()
                .push(
                    column![
                        row![
                            text(&peer.name).size(15),
                            container(text(os_label(peer.os)).size(11))
                                .padding([2, 8])
                                .style(theme::badge_container(theme::ACCENT_GREEN)),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                        text(format!("{}  ·  {}", peer.device_id, peer.addr))
                            .size(12)
                            .color(theme::TEXT_MUTED),
                    ]
                    .spacing(4),
                )
                .push(Space::new().width(Length::Fill))
                .push(
                    button(text("选中连接").size(13))
                        .padding([7, 14])
                        .style(theme::primary_button)
                        .on_press(Message::SelectDiscoveredPeer(peer.clone())),
                )
                .align_y(Alignment::Center),
        )
        .padding(12)
        .width(Length::Fill)
        .style(theme::item_container);
        list = list.push(card);
    }
    list.into()
}

fn view_recent_list(app: &EntangleApp) -> Element<'_, Message> {
    if app.config.recent_peers.is_empty() {
        return container(text("暂无历史连接记录").size(13).color(theme::TEXT_MUTED))
            .padding(24)
            .into();
    }
    let mut list = Column::new().spacing(10);
    for peer in &app.config.recent_peers {
        list = list.push(
            container(
                row![
                    column![
                        text(&peer.name).size(14),
                        text(format!("{} · {}", peer.addr, os_label(peer.os)))
                            .size(12)
                            .color(theme::TEXT_MUTED),
                    ]
                    .spacing(4),
                    Space::new().width(Length::Fill),
                    button(text("填入地址").size(12))
                        .padding([6, 12])
                        .style(theme::secondary_button)
                        .on_press(Message::SelectRecentAddr(peer.addr.clone())),
                ]
                .align_y(Alignment::Center),
            )
            .padding(12)
            .width(Length::Fill)
            .style(theme::item_container),
        );
    }
    list.into()
}

fn view_trusted_list(app: &EntangleApp) -> Element<'_, Message> {
    if app.config.trusted_devices.is_empty() {
        return container(
            text("暂无可信设备。首次认证时勾选「加入可信设备列表」即可免密连接。")
                .size(13)
                .color(theme::TEXT_MUTED),
        )
        .padding(24)
        .into();
    }
    let mut list = Column::new().spacing(10);
    for dev in &app.config.trusted_devices {
        list = list.push(
            container(
                row![
                    column![
                        text(&dev.name).size(14),
                        text(format!("{} · {}", dev.device_id, os_label(dev.os)))
                            .size(12)
                            .color(theme::TEXT_MUTED),
                    ]
                    .spacing(4),
                    Space::new().width(Length::Fill),
                    button(text("移除信任").size(12))
                        .padding([6, 12])
                        .style(theme::danger_button)
                        .on_press(Message::RevokeTrustedDevice(dev.device_id.clone())),
                ]
                .align_y(Alignment::Center),
            )
            .padding(12)
            .width(Length::Fill)
            .style(theme::item_container),
        );
    }
    list.into()
}

pub fn os_label(os: OsKind) -> &'static str {
    match os {
        OsKind::MacOs => "macOS",
        OsKind::Windows => "Windows",
        OsKind::Linux => "Linux",
        OsKind::Other => "Other",
    }
}
