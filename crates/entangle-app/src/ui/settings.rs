use entangle_proto::VideoCodecKind;
use entangle_transport::WanSignalingStatus;
use iced::widget::{Space, button, column, container, row, text, text_input, toggler};
use iced::{Alignment, Element, Length};

use crate::app::EntangleApp;
use crate::message::Message;
use crate::ui::theme;

pub fn view_settings(app: &EntangleApp) -> Element<'_, Message> {
    let codec_btn = |codec: VideoCodecKind| {
        let style = if app.config.preferred_codec == codec {
            theme::active_tab_button
        } else {
            theme::secondary_button
        };
        button(text(codec.label()).size(12))
            .padding([6, 12])
            .style(style)
            .on_press(Message::SettingSelectCodec(codec))
    };

    column![
        // General & Security
        container(
            column![
                text("通用与安全设置").size(15),
                row![
                    text("本机显示名称").size(13).width(Length::Fixed(140.0)),
                    text_input("设备名称", &app.config.device_name)
                        .on_input(Message::SettingDeviceNameChanged)
                        .padding(8)
                        .width(Length::Fill),
                ]
                .align_y(Alignment::Center),
                row![
                    text("固定访问密码（可选）").size(13).width(Length::Fixed(140.0)),
                    text_input(
                        "留空则仅使用 6 位动态连接码",
                        app.config.fixed_password.as_deref().unwrap_or(""),
                    )
                    .on_input(Message::SettingFixedPasswordChanged)
                    .secure(true)
                    .padding(8)
                    .width(Length::Fill),
                ]
                .align_y(Alignment::Center),
                row![
                    text("陌生设备接入需本机人工确认").size(13),
                    Space::new().width(Length::Fill),
                    toggler(app.config.require_manual_approval)
                        .on_toggle(Message::SettingToggleManualApproval),
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(10)
        )
        .padding(14)
        .width(Length::Fill)
        .style(theme::item_container),
        // Media preferences
        container(
            column![
                text("音视频与剪贴板").size(15),
                row![
                    text("首选视频编码器").size(13).width(Length::Fixed(140.0)),
                    codec_btn(VideoCodecKind::H264),
                    codec_btn(VideoCodecKind::H265),
                    codec_btn(VideoCodecKind::RawRgba),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                row![
                    text("默认开启远程音频回传").size(13),
                    Space::new().width(Length::Fill),
                    toggler(app.config.audio_enabled).on_toggle(Message::SettingToggleDefaultAudio),
                ]
                .align_y(Alignment::Center),
                row![
                    text("默认开启双向剪贴板同步").size(13),
                    Space::new().width(Length::Fill),
                    toggler(app.config.clipboard_sync_enabled)
                        .on_toggle(Message::SettingToggleDefaultClipboard),
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(10)
        )
        .padding(14)
        .width(Length::Fill)
        .style(theme::item_container),
        // Public Internet (WAN) via Cloudflare Workers Signaling + P2P Hole-Punch + WSS Relay
        container(
            column![
                row![
                    text("公网远程控制（Cloudflare Workers 信令 + P2P/中继）").size(15),
                    Space::new().width(Length::Fill),
                    {
                        let (label, color) = match &app.wan_status {
                            WanSignalingStatus::Connected => ("信令已连接", theme::ACCENT_GREEN),
                            WanSignalingStatus::Connecting => ("连接中...", theme::ACCENT_AMBER),
                            WanSignalingStatus::Disconnected(_) => ("已断开(重连中)", theme::ACCENT_RED),
                            WanSignalingStatus::Disabled => ("未启用", theme::TEXT_MUTED),
                        };
                        container(text(label).size(11))
                            .padding([2, 8])
                            .style(theme::badge_container(color))
                    },
                ]
                .align_y(Alignment::Center),
                row![
                    text("启用公网远程控制").size(13),
                    Space::new().width(Length::Fill),
                    toggler(app.config.wan.enabled).on_toggle(Message::SettingToggleWanEnabled),
                ]
                .align_y(Alignment::Center),
                text("部署仓库中 server/cloudflare-signaling 后，填入 Worker 域名即可通过设备码跨公网控制。端到端 TLS 1.3 加密终止在两端电脑，中继节点无法解密任何内容。")
                    .size(12)
                    .color(theme::TEXT_MUTED),
                row![
                    text("Cloudflare Worker URL").size(13).width(Length::Fixed(155.0)),
                    text_input(
                        "https://computer-entangle-signaling.<account>.workers.dev",
                        &app.config.wan.signaling_url
                    )
                    .on_input(Message::SettingWanSignalingChanged)
                    .padding(8)
                    .width(Length::Fill),
                ]
                .align_y(Alignment::Center),
                row![
                    text("访问令牌 (可选)").size(13).width(Length::Fixed(155.0)),
                    text_input(
                        "与 wrangler secret put SIGNALING_TOKEN 一致",
                        &app.config.wan.auth_token
                    )
                    .on_input(Message::SettingWanAuthTokenChanged)
                    .secure(true)
                    .padding(8)
                    .width(Length::Fill),
                ]
                .align_y(Alignment::Center),
                row![
                    text("STUN 服务器列表").size(13).width(Length::Fixed(155.0)),
                    text_input(
                        "stun:stun.l.google.com:19302, stun:stun.cloudflare.com:3478",
                        &app.wan_stun_input
                    )
                    .on_input(Message::SettingWanStunChanged)
                    .padding(8)
                    .width(Length::Fill),
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(10)
        )
        .padding(14)
        .width(Length::Fill)
        .style(theme::item_container),
        row![
            Space::new().width(Length::Fill),
            button(text("保存配置").size(13))
                .padding([8, 20])
                .style(theme::primary_button)
                .on_press(Message::SettingSave),
        ],
    ]
    .spacing(12)
    .into()
}
