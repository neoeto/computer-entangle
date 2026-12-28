use entangle_identity::ThemeMode;
use entangle_proto::VideoCodecKind;
use entangle_transport::WanSignalingStatus;
use iced::widget::{Space, button, column, container, row, rule, text, text_input, toggler};
use iced::{Alignment, Color, Element, Length};

use crate::app::EntangleApp;
use crate::message::Message;
use crate::ui::theme::UiPalette;
use crate::ui::{icons, theme};
use crate::updater::CURRENT_VERSION;

const LABEL_WIDTH: f32 = 160.0;

pub fn view_settings(app: &EntangleApp) -> Element<'_, Message> {
    let p = app.palette();

    let theme_btn = |mode: ThemeMode, icon_bytes: &'static [u8]| {
        let active = app.config.theme_mode == mode;
        let icon_color = if active {
            if p.is_dark {
                p.accent_sky
            } else {
                p.accent_blue_deep
            }
        } else {
            p.text_muted
        };
        button(
            row![
                icons::icon(icon_bytes, 13.0, icon_color),
                text(mode.label())
                    .size(12)
                    .font(if active {
                        theme::FONT_SEMIBOLD
                    } else {
                        theme::FONT_MEDIUM
                    }),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        )
        .padding([6, 14])
        .style(theme::segmented_tab_button(active))
        .on_press(Message::SettingSelectTheme(mode))
    };

    let codec_btn = |codec: VideoCodecKind| {
        let active = app.config.preferred_codec == codec;
        button(
            text(codec.label())
                .size(12)
                .font(if active {
                    theme::FONT_SEMIBOLD
                } else {
                    theme::FONT_MEDIUM
                }),
        )
        .padding([6, 14])
        .style(theme::segmented_tab_button(active))
        .on_press(Message::SettingSelectCodec(codec))
    };

    let (wan_label, wan_color) = match &app.wan_status {
        WanSignalingStatus::Connected => ("信令已连接", p.accent_green),
        WanSignalingStatus::Connecting => ("连接中...", p.accent_amber),
        WanSignalingStatus::Disconnected(_) => ("重连中", p.accent_red),
        WanSignalingStatus::Disabled => ("未启用", p.text_muted),
    };

    column![
        // Section 1: General & Security
        section_header(icons::SHIELD_CHECK, p.accent_sky, "通用与安全", None, p),
        column![
            row![
                text("外观主题")
                    .size(13)
                    .color(p.text_secondary)
                    .width(Length::Fixed(LABEL_WIDTH)),
                container(
                    row![
                        theme_btn(ThemeMode::Dark, icons::MOON),
                        theme_btn(ThemeMode::Light, icons::SUN),
                        theme_btn(ThemeMode::System, icons::SUN_MOON),
                    ]
                    .spacing(4)
                )
                .padding(3)
                .style(theme::inset_well_container),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
            form_row(
                "本机显示名称",
                text_input("设备名称", &app.config.device_name)
                    .on_input(Message::SettingDeviceNameChanged)
                    .size(13)
                    .padding([8, 12])
                    .style(theme::text_input_style)
                    .width(Length::Fill),
                p,
            ),
            form_row(
                "固定访问密码（可选）",
                text_input(
                    "留空则仅使用 6 位动态连接码",
                    app.config.fixed_password.as_deref().unwrap_or(""),
                )
                .on_input(Message::SettingFixedPasswordChanged)
                .secure(true)
                .size(13)
                .padding([8, 12])
                .style(theme::text_input_style)
                .width(Length::Fill),
                p,
            ),
            toggle_row(
                "陌生设备接入需本机人工确认",
                "未在可信列表中的主控端发起连接时，弹出本机二次确认提示",
                app.config.require_manual_approval,
                Message::SettingToggleManualApproval,
                p,
            ),
            toggle_row(
                "关闭主窗口时最小化到系统托盘",
                "保持后台持续在线以接收局域网与公网远程连接，可从菜单栏/托盘随时恢复窗口或完全退出",
                app.config.minimize_to_tray,
                Message::SettingToggleMinimizeToTray,
                p,
            ),
            toggle_row(
                "开机自动启动（无人值守模式）",
                "系统登录后自动在托盘/菜单栏静默运行（macOS LaunchAgent / Windows 登录启动项）",
                app.config.auto_start,
                Message::SettingToggleAutoStart,
                p,
            ),
            toggle_row(
                "允许主控端开启隐私防窥模式",
                "允许远程主控一键黑屏并锁定本机键鼠（断连或连按 3 次 Esc 立即自动恢复）",
                app.config.allow_privacy_mode,
                Message::SettingToggleAllowPrivacyMode,
                p,
            ),
            toggle_row(
                "允许主控端打开轻量远程终端",
                "允许已认证主控通过独立加密流启动本机 Shell 终端（关闭后仅允许桌面控制与文件传输）",
                app.config.allow_remote_terminal,
                Message::SettingToggleAllowRemoteTerminal,
                p,
            ),
            toggle_row(
                "允许主控端在屏幕绘制渐隐批注",
                "允许远程协助方在本机屏幕上绘制红圈、箭头或画笔批注（鼠标点击穿透、自动渐隐，断连立即清除）",
                app.config.allow_screen_annotation,
                Message::SettingToggleAllowScreenAnnotation,
                p,
            ),
            toggle_row(
                "允许主控端创建独享虚拟屏 (macOS)",
                "允许主控端在已有物理显示器时按视口分辨率/HiDPI 创建独立虚拟屏（不打乱物理屏窗口，断开自动销毁）",
                app.config.allow_virtual_display,
                Message::SettingToggleAllowVirtualDisplay,
                p,
            ),
            toggle_row(
                "开启局域网 Web 直连（浏览器免安装访问）",
                "在本机启动内置 HTTPS/WSS 服务（默认端口 29481），同局域网浏览器打开即可端到端加密直连，无需公网中继",
                app.config.lan_web_enabled,
                Message::SettingToggleLanWebEnabled,
                p,
            ),
            toggle_row(
                "启动时自动检查新版本",
                "静默查询 GitHub Releases 最新发行版并在有更新时温和提示",
                app.config.check_updates_on_startup,
                Message::SettingToggleCheckUpdatesOnStartup,
                p,
            ),
            row![
                column![
                    text(format!("当前版本 v{CURRENT_VERSION}"))
                        .size(13)
                        .font(theme::FONT_MEDIUM)
                        .color(p.text_primary),
                    text(
                        app.available_update
                            .as_ref()
                            .map(|u| format!("发现新版本 {}，可点击右侧前往下载", u.latest_tag))
                            .unwrap_or_else(|| "通过 GitHub Releases 自动检测 macOS / Windows 发行版".into())
                    )
                    .size(11.5)
                    .color(if app.available_update.is_some() {
                        p.accent_green
                    } else {
                        p.text_muted
                    }),
                ]
                .spacing(2),
                Space::new().width(Length::Fill),
                if let Some(upd) = &app.available_update {
                    let target = upd.asset_url.clone().unwrap_or_else(|| upd.html_url.clone());
                    Element::from(
                        button(
                            row![
                                icons::icon(icons::DOWNLOAD, 12.5, Color::WHITE),
                                text(format!("下载 {}", upd.latest_tag))
                                    .size(12)
                                    .font(theme::FONT_MEDIUM),
                            ]
                            .spacing(5)
                            .align_y(Alignment::Center),
                        )
                        .padding([6, 13])
                        .style(theme::primary_button)
                        .on_press(Message::OpenUpdateDownload(target)),
                    )
                } else {
                    let label = if app.checking_update {
                        "检查中..."
                    } else {
                        "立即检查更新"
                    };
                    let mut btn = button(
                        row![
                            icons::icon(icons::REFRESH, 12.5, p.text_secondary),
                            text(label).size(12),
                        ]
                        .spacing(5)
                        .align_y(Alignment::Center),
                    )
                    .padding([6, 13])
                    .style(theme::secondary_button);
                    if !app.checking_update {
                        btn = btn.on_press(Message::CheckForUpdatesManual);
                    }
                    btn.into()
                },
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        ]
        .spacing(12),
        rule::horizontal(1).style(theme::rule_style),
        // Section 2: Media & Clipboard
        section_header(icons::VIDEO, p.accent_cyan, "音视频与剪贴板", None, p),
        column![
            row![
                text("首选视频编码器")
                    .size(13)
                    .color(p.text_secondary)
                    .width(Length::Fixed(LABEL_WIDTH)),
                container(
                    row![
                        codec_btn(VideoCodecKind::H265),
                        codec_btn(VideoCodecKind::H264),
                        codec_btn(VideoCodecKind::LosslessRgba),
                        codec_btn(VideoCodecKind::RawRgba),
                    ]
                    .spacing(4)
                )
                .padding(3)
                .style(theme::inset_well_container),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
            toggle_row(
                "默认开启远程音频回传",
                "建立控制会话后自动回传被控端系统声音（Opus 低延迟流）",
                app.config.audio_enabled,
                Message::SettingToggleDefaultAudio,
                p,
            ),
            toggle_row(
                "默认开启双向剪贴板同步",
                "自动同步两端文本、PNG 图片与复制的文件/文件夹（支持 Cmd+C / Ctrl+V 直接粘贴，BLAKE3 校验）",
                app.config.clipboard_sync_enabled,
                Message::SettingToggleDefaultClipboard,
                p,
            ),
            toggle_row(
                "连接 macOS 主机时默认开启独享虚拟屏",
                "作为主控连接支持独享虚拟屏的 macOS 主机时，自动创建匹配本机视口与 HiDPI 的独立虚拟屏",
                app.config.prefer_exclusive_virtual_display,
                Message::SettingTogglePreferExclusiveVirtualDisplay,
                p,
            ),
        ]
        .spacing(12),
        rule::horizontal(1).style(theme::rule_style),
        // Section 3: WAN Remote Control
        section_header(
            icons::GLOBE,
            p.accent_blue_light,
            "公网远程控制（Cloudflare Workers 信令 + P2P / 中继）",
            Some((wan_label, wan_color)),
            p,
        ),
        column![
            toggle_row(
                "启用公网远程控制",
                "通过设备码跨公网直连，并发尝试 UDP NAT 打洞与 443 端口 WSS 加密中继",
                app.config.wan.enabled,
                Message::SettingToggleWanEnabled,
                p,
            ),
            container(
                row![
                    icons::icon(icons::SHIELD_CHECK, 15.0, p.accent_sky),
                    text("端到端 TLS 1.3 加密始终终止在两端电脑之间，信令与中继节点无法解密任何画面、键鼠或文件数据。")
                        .size(12)
                        .color(p.text_secondary),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([9, 12])
            .width(Length::Fill)
            .style(theme::alert_card_container(p.accent_blue)),
            form_row(
                "Cloudflare Worker URL",
                text_input(
                    "https://computer-entangle-signaling.<account>.workers.dev",
                    &app.config.wan.signaling_url,
                )
                .on_input(Message::SettingWanSignalingChanged)
                .font(theme::FONT_MONO)
                .size(12.5)
                .padding([8, 12])
                .style(theme::text_input_style)
                .width(Length::Fill),
                p,
            ),
            form_row(
                "访问令牌（可选）",
                text_input(
                    "与 wrangler secret put SIGNALING_TOKEN 一致",
                    &app.config.wan.auth_token,
                )
                .on_input(Message::SettingWanAuthTokenChanged)
                .secure(true)
                .size(12.5)
                .padding([8, 12])
                .style(theme::text_input_style)
                .width(Length::Fill),
                p,
            ),
            form_row(
                "STUN 服务器列表",
                text_input(
                    "stun:stun.l.google.com:19302, stun:stun.cloudflare.com:3478",
                    &app.wan_stun_input,
                )
                .on_input(Message::SettingWanStunChanged)
                .font(theme::FONT_MONO)
                .size(12.5)
                .padding([8, 12])
                .style(theme::text_input_style)
                .width(Length::Fill),
                p,
            ),
        ]
        .spacing(12),
        // Action Footer
        row![
            Space::new().width(Length::Fill),
            button(
                row![
                    icons::icon(icons::CHECK, 14.0, Color::WHITE),
                    text("保存配置").size(13).font(theme::FONT_SEMIBOLD),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([9, 22])
            .style(theme::primary_button)
            .on_press(Message::SettingSave),
        ]
        .padding([6, 0]),
    ]
    .spacing(16)
    .padding([4, 4])
    .into()
}

fn section_header<'a>(
    svg_bytes: &'static [u8],
    icon_color: Color,
    title: &'static str,
    badge: Option<(&'static str, Color)>,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let mut r = row![
        icons::icon(svg_bytes, 16.0, icon_color),
        text(title)
            .size(14.5)
            .font(theme::FONT_SEMIBOLD)
            .color(p.text_primary),
        Space::new().width(Length::Fill),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    if let Some((label, color)) = badge {
        r = r.push(
            container(text(label).size(11).font(theme::FONT_MEDIUM))
                .padding([3, 9])
                .style(theme::badge_container(color)),
        );
    }

    r.into()
}

fn form_row<'a>(
    label: &'static str,
    input: impl Into<Element<'a, Message>>,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    row![
        text(label)
            .size(13)
            .color(p.text_secondary)
            .width(Length::Fixed(LABEL_WIDTH)),
        input.into(),
    ]
    .spacing(12)
    .align_y(Alignment::Center)
    .into()
}

fn toggle_row<'a>(
    title: &'static str,
    subtitle: &'static str,
    value: bool,
    on_toggle: impl Fn(bool) -> Message + 'a,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    row![
        column![
            text(title)
                .size(13)
                .font(theme::FONT_MEDIUM)
                .color(p.text_primary),
            text(subtitle).size(11.5).color(p.text_muted),
        ]
        .spacing(2),
        Space::new().width(Length::Fill),
        toggler(value)
            .size(20.0)
            .style(theme::toggler_style)
            .on_toggle(on_toggle),
    ]
    .spacing(12)
    .align_y(Alignment::Center)
    .into()
}
