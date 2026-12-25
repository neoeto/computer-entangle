use entangle_proto::VideoCodecKind;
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
        // Phase-2 WAN Extensibility Card
        container(
            column![
                row![
                    text("公网远程控制扩展（v2 预留）").size(15),
                    Space::new().width(Length::Fill),
                    container(text("即将支持").size(11))
                        .padding([2, 8])
                        .style(theme::badge_container(theme::ACCENT_AMBER)),
                ]
                .align_y(Alignment::Center),
                text("传输层已基于 QUIC 可插拔 AsyncUdpSocket 预留信令、ICE/STUN NAT 穿透与加密中继接口。")
                    .size(12)
                    .color(theme::TEXT_MUTED),
                row![
                    text("信令服务器 URL").size(13).width(Length::Fixed(140.0)),
                    text_input("wss://signal.example.com", &app.config.wan.signaling_url)
                        .on_input(Message::SettingWanSignalingChanged)
                        .padding(8)
                        .width(Length::Fill),
                ]
                .align_y(Alignment::Center),
                row![
                    text("中继服务器 URL").size(13).width(Length::Fixed(140.0)),
                    text_input("https://relay.example.com", &app.config.wan.relay_url)
                        .on_input(Message::SettingWanRelayChanged)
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
