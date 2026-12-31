use entangle_identity::{
    AuditEventKind, AuditLogEntry, ControlGlowColor, ControlGlowIntensity, ControlGlowStyle,
    ThemeMode, format_unix_local,
};
use entangle_proto::VideoCodecKind;
use entangle_transport::WanSignalingStatus;
use iced::widget::{
    Column, Space, button, column, container, row, rule, scrollable, text, text_input, toggler,
};
use iced::{Alignment, Background, Border, Color, Element, Length};

use crate::app::EntangleApp;
use crate::message::{AuditFilter, Message};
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

    let fps_btn = |label: &'static str, cap: Option<u8>| {
        let active = app.config.default_max_fps == cap;
        button(
            text(label)
                .size(12)
                .font(if active {
                    theme::FONT_SEMIBOLD
                } else {
                    theme::FONT_MEDIUM
                }),
        )
        .padding([6, 13])
        .style(theme::segmented_tab_button(active))
        .on_press(Message::SettingSetDefaultMaxFps(cap))
    };

    let (wan_label, wan_color) = match &app.wan_status {
        WanSignalingStatus::Connected => ("信令已连接", p.accent_green),
        WanSignalingStatus::Connecting => ("连接中...", p.accent_amber),
        WanSignalingStatus::Disconnected(_) => ("重连中", p.accent_red),
        WanSignalingStatus::Disabled => ("未启用", p.text_muted),
    };

    let device_name_dirty = app.device_name_draft.trim() != app.config.device_name.trim();
    let fixed_password_dirty =
        app.fixed_password_draft != app.config.fixed_password.as_deref().unwrap_or("");
    let wan_dirty = app.wan_draft_dirty();
    let wan_needs_attention =
        wan_dirty || (app.config.wan.enabled && !matches!(app.wan_status, WanSignalingStatus::Connected));

    let inline_apply_btn = |dirty: bool, msg: Message| {
        let mut btn = button(
            text(if dirty { "应用" } else { "已保存" })
                .size(12)
                .font(if dirty {
                    theme::FONT_SEMIBOLD
                } else {
                    theme::FONT_MEDIUM
                }),
        )
        .padding([8, 14])
        .style(if dirty {
            theme::primary_button
        } else {
            theme::secondary_button
        });
        if dirty {
            btn = btn.on_press(msg);
        }
        btn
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
                row![
                    text_input("设备名称", &app.device_name_draft)
                        .on_input(Message::SettingDeviceNameChanged)
                        .on_submit(Message::SettingSaveDeviceName)
                        .size(13)
                        .padding([8, 12])
                        .style(theme::text_input_style)
                        .width(Length::Fill),
                    inline_apply_btn(device_name_dirty, Message::SettingSaveDeviceName),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                p,
            ),
            form_row(
                "固定访问密码（可选）",
                row![
                    text_input(
                        "留空则仅使用 6 位动态连接码",
                        &app.fixed_password_draft,
                    )
                    .on_input(Message::SettingFixedPasswordChanged)
                    .on_submit(Message::SettingSaveFixedPassword)
                    .secure(true)
                    .size(13)
                    .padding([8, 12])
                    .style(theme::text_input_style)
                    .width(Length::Fill),
                    inline_apply_btn(fixed_password_dirty, Message::SettingSaveFixedPassword),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                p,
            ),
            toggle_row(
                "陌生设备接入需本机人工确认",
                "未在可信列表中的主控端发起连接时，弹出本机二次确认提示（支持按会话勾选细粒度权限）",
                app.config.require_manual_approval,
                Message::SettingToggleManualApproval,
                p,
            ),
            toggle_row(
                "主控断开连接后自动锁定本机屏幕",
                "当远程桌面控制会话结束时自动锁定操作系统屏幕，防止无人值守主机保持解锁状态",
                app.config.auto_lock_on_disconnect,
                Message::SettingToggleAutoLockOnDisconnect,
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
                "允许主控端在屏幕绘制批注",
                "允许远程协助方在本机屏幕上绘制红圈、箭头或画笔批注（鼠标点击穿透、支持橡皮擦与一键清除，断连立即清除）",
                app.config.allow_screen_annotation,
                Message::SettingToggleAllowScreenAnnotation,
                p,
            ),
            view_control_glow_settings(app, p),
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
            row![
                column![
                    text("默认最高帧率")
                        .size(13)
                        .color(p.text_secondary),
                    text("降帧同时缩减码率，适合弱网或省流办公")
                        .size(11)
                        .color(p.text_muted),
                ]
                .spacing(2)
                .width(Length::Fixed(LABEL_WIDTH)),
                container(
                    row![
                        fps_btn("自动", None),
                        fps_btn("60 fps", Some(60)),
                        fps_btn("30 fps", Some(30)),
                        fps_btn("20 fps", Some(20)),
                        fps_btn("15 fps", Some(15)),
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
                    &app.wan_signaling_url_draft,
                )
                .on_input(Message::SettingWanSignalingChanged)
                .on_submit(Message::SettingApplyWanConfig)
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
                    &app.wan_auth_token_draft,
                )
                .on_input(Message::SettingWanAuthTokenChanged)
                .on_submit(Message::SettingApplyWanConfig)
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
                .on_submit(Message::SettingApplyWanConfig)
                .font(theme::FONT_MONO)
                .size(12.5)
                .padding([8, 12])
                .style(theme::text_input_style)
                .width(Length::Fill),
                p,
            ),
            row![
                text(if wan_dirty {
                    "公网参数有未应用的修改"
                } else {
                    "上方所有开关与单选均即时生效；修改公网地址或令牌后点击右侧应用"
                })
                .size(11.5)
                .color(if wan_dirty {
                    p.accent_amber
                } else {
                    p.text_muted
                }),
                Space::new().width(Length::Fill),
                button(
                    row![
                        icons::icon(
                            icons::CHECK,
                            14.0,
                            if wan_needs_attention {
                                Color::WHITE
                            } else {
                                p.text_secondary
                            },
                        ),
                        text(if app.config.wan.enabled {
                            "应用并重连公网"
                        } else {
                            "保存公网参数"
                        })
                        .size(12.5)
                        .font(theme::FONT_SEMIBOLD),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .padding([8, 18])
                .style(if wan_needs_attention {
                    theme::primary_button
                } else {
                    theme::secondary_button
                })
                .on_press(Message::SettingApplyWanConfig),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        ]
        .spacing(12),
        rule::horizontal(1).style(theme::rule_style),
        // Section 4: Local Security Audit Log
        view_audit_log_section(app, p),
    ]
    .spacing(16)
    .padding([4, 4])
    .into()
}

fn view_control_glow_settings<'a>(
    app: &'a EntangleApp,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let glow = app.config.control_glow;
    let is_live_controlled = !app.host_controlled_display_ids.is_empty();
    let is_previewing = app.host_glow_preview_until.is_some();

    let mut panel = column![toggle_row(
        "被控时显示屏幕外框辉光提示",
        "在正在被远程控制的屏幕四边显示柔和辉光动画，仅本机可见（不进入远程画面且鼠标点击穿透）",
        glow.enabled,
        Message::SettingToggleControlGlowEnabled,
        p,
    )]
    .spacing(10);

    if glow.enabled {
        let style_btns = ControlGlowStyle::ALL.into_iter().fold(
            iced::widget::Row::new().spacing(4),
            |r, style| {
                let active = glow.style == style;
                r.push(
                    button(
                        text(style.label())
                            .size(12)
                            .font(if active {
                                theme::FONT_SEMIBOLD
                            } else {
                                theme::FONT_MEDIUM
                            }),
                    )
                    .padding([5, 12])
                    .style(theme::segmented_tab_button(active))
                    .on_press(Message::SettingSelectControlGlowStyle(style)),
                )
            },
        );

        let color_btns = ControlGlowColor::ALL.into_iter().fold(
            iced::widget::Row::new().spacing(4),
            |r, color| {
                let active = glow.color == color;
                let (rgb, _) = color.rgb_pair();
                let swatch = Color::from_rgb8(rgb[0], rgb[1], rgb[2]);
                let dot = container(Space::new())
                    .width(Length::Fixed(8.0))
                    .height(Length::Fixed(8.0))
                    .style(move |_theme: &iced::Theme| container::Style {
                        background: Some(Background::Color(swatch)),
                        border: Border {
                            radius: 4.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    });
                r.push(
                    button(
                        row![
                            dot,
                            text(color.label())
                                .size(11.5)
                                .font(if active {
                                    theme::FONT_SEMIBOLD
                                } else {
                                    theme::FONT_MEDIUM
                                }),
                        ]
                        .spacing(5)
                        .align_y(Alignment::Center),
                    )
                    .padding([5, 10])
                    .style(theme::segmented_tab_button(active))
                    .on_press(Message::SettingSelectControlGlowColor(color)),
                )
            },
        );

        let intensity_btns = ControlGlowIntensity::ALL.into_iter().fold(
            iced::widget::Row::new().spacing(4),
            |r, intensity| {
                let active = glow.intensity == intensity;
                r.push(
                    button(
                        text(intensity.label())
                            .size(12)
                            .font(if active {
                                theme::FONT_SEMIBOLD
                            } else {
                                theme::FONT_MEDIUM
                            }),
                    )
                    .padding([5, 12])
                    .style(theme::segmented_tab_button(active))
                    .on_press(Message::SettingSelectControlGlowIntensity(intensity)),
                )
            },
        );

        let preview_footer: Element<'a, Message> = if is_live_controlled {
            row![
                icons::icon(icons::CHECK_CIRCLE, 13.0, p.accent_green),
                text("当前已有远程会话在线，修改以上选项将实时生效于被控屏幕")
                    .size(11.5)
                    .color(p.accent_green),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into()
        } else {
            row![
                text(if is_previewing {
                    "正在主屏幕预览外框辉光（切换上方风格、配色或强度可实时观察）"
                } else {
                    "未连接时可在当前主屏幕快速预览 3 秒实际效果"
                })
                .size(11.5)
                .color(if is_previewing {
                    p.accent_sky
                } else {
                    p.text_muted
                }),
                Space::new().width(Length::Fill),
                button(
                    text(if is_previewing {
                        "停止预览"
                    } else {
                        "预览效果 (3秒)"
                    })
                    .size(12)
                    .font(theme::FONT_MEDIUM),
                )
                .padding([5, 12])
                .style(if is_previewing {
                    theme::primary_button
                } else {
                    theme::secondary_button
                })
                .on_press(Message::SettingPreviewControlGlow),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .into()
        };

        let sub_panel = container(
            column![
                row![
                    text("动画风格")
                        .size(12.5)
                        .color(p.text_secondary)
                        .width(Length::Fixed(78.0)),
                    container(style_btns)
                        .padding(3)
                        .style(theme::item_container),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                row![
                    text("辉光配色")
                        .size(12.5)
                        .color(p.text_secondary)
                        .width(Length::Fixed(78.0)),
                    container(color_btns)
                        .padding(3)
                        .style(theme::item_container),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                row![
                    text("辉光强度")
                        .size(12.5)
                        .color(p.text_secondary)
                        .width(Length::Fixed(78.0)),
                    container(intensity_btns)
                        .padding(3)
                        .style(theme::item_container),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                preview_footer,
            ]
            .spacing(10),
        )
        .padding([12, 14])
        .width(Length::Fill)
        .style(theme::inset_well_container);

        panel = panel.push(sub_panel);
    }

    panel.into()
}

fn view_audit_log_section<'a>(
    app: &'a EntangleApp,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let filter_btn = |label: &'static str, filter: AuditFilter| {
        let active = app.audit_filter == filter;
        button(
            text(label)
                .size(11.5)
                .font(if active {
                    theme::FONT_SEMIBOLD
                } else {
                    theme::FONT_MEDIUM
                }),
        )
        .padding([4, 10])
        .style(theme::segmented_tab_button(active))
        .on_press(Message::AuditLogFilterChanged(filter))
    };

    let filtered: Vec<&AuditLogEntry> = app
        .audit_entries
        .iter()
        .filter(|e| match app.audit_filter {
            AuditFilter::All => true,
            AuditFilter::Session => e.category_tag() == "session",
            AuditFilter::File => e.category_tag() == "file",
            AuditFilter::Security => e.category_tag() == "security",
        })
        .collect();

    let list_body: Element<'a, Message> = if filtered.is_empty() {
        container(
            text("暂无匹配的安全审计记录")
                .size(12)
                .color(p.text_muted),
        )
        .width(Length::Fill)
        .padding([24, 16])
        .center_x(Length::Fill)
        .into()
    } else {
        let mut rows = Column::new().spacing(6);
        for entry in filtered.iter().take(120) {
            let (badge_text, badge_color, detail) = format_audit_entry(entry, p);
            let ts = format_unix_local(entry.timestamp_unix_secs);
            rows = rows.push(
                container(
                    row![
                        container(
                            text(badge_text)
                                .size(10.5)
                                .font(theme::FONT_SEMIBOLD),
                        )
                        .padding([2, 7])
                        .style(theme::badge_container(badge_color)),
                        column![
                            text(detail).size(12).color(p.text_primary),
                            text(ts)
                                .size(10.5)
                                .font(theme::FONT_MONO)
                                .color(p.text_muted),
                        ]
                        .spacing(2)
                        .width(Length::Fill),
                    ]
                    .spacing(9)
                    .align_y(Alignment::Center),
                )
                .padding([7, 10])
                .width(Length::Fill)
                .style(theme::item_container),
            );
        }
        scrollable(rows)
            .height(Length::Fixed(240.0))
            .direction(theme::slim_scrollbar())
            .style(theme::scrollable_style)
            .into()
    };

    column![
        section_header(icons::SHIELD_ALERT, p.accent_amber, "本地安全审计日志", None, p),
        text("持久化记录本机被控端的连接认证失败、自动轮换连接码、拒绝接入、会话起止、文件传输与安全策略变更（仅存于本机）。")
            .size(11.5)
            .color(p.text_muted),
        row![
            container(
                row![
                    filter_btn("全部", AuditFilter::All),
                    filter_btn("会话", AuditFilter::Session),
                    filter_btn("文件", AuditFilter::File),
                    filter_btn("安全告警", AuditFilter::Security),
                ]
                .spacing(4),
            )
            .padding(3)
            .style(theme::inset_well_container),
            Space::new().width(Length::Fill),
            button(
                row![
                    icons::icon(icons::REFRESH, 12.0, p.text_secondary),
                    text("刷新").size(11.5),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 10])
            .style(theme::secondary_button)
            .on_press(Message::AuditLogRefresh),
            button(
                row![
                    icons::icon(icons::DOWNLOAD, 12.0, p.text_secondary),
                    text("导出 JSON").size(11.5),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 10])
            .style(theme::secondary_button)
            .on_press(Message::AuditLogExport),
            button(
                row![
                    icons::icon(icons::TRASH, 12.0, p.text_danger_ghost),
                    text("清空").size(11.5),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 10])
            .style(theme::danger_ghost_button)
            .on_press(Message::AuditLogClear),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        container(list_body)
            .padding(8)
            .width(Length::Fill)
            .style(theme::inset_well_container),
    ]
    .spacing(10)
    .into()
}

fn format_audit_entry(
    entry: &AuditLogEntry,
    p: &'static UiPalette,
) -> (&'static str, Color, String) {
    match &entry.kind {
        AuditEventKind::AuthFailed {
            source,
            route,
            reason,
            pin_rotated,
        } => {
            let suffix = if *pin_rotated {
                " [已自动轮换连接码]"
            } else {
                ""
            };
            (
                "认证失败",
                p.accent_red,
                format!("[{route}] 来源 {source}: {reason}{suffix}"),
            )
        }
        AuditEventKind::ApprovalDenied {
            device_name,
            device_id,
            remote_addr,
            reason,
        } => (
            "拒绝接入",
            p.accent_amber,
            format!("{device_name} ({device_id} · {remote_addr}): {reason}"),
        ),
        AuditEventKind::SessionStarted {
            device_name,
            route,
            remote_addr,
            session_mode,
            permissions,
            ..
        } => (
            "会话开始",
            p.accent_green,
            format!(
                "{device_name} [{route}/{session_mode}] ({remote_addr}) · 权限: {}",
                permissions.summary_label()
            ),
        ),
        AuditEventKind::SessionEnded {
            device_name,
            route,
            duration_secs,
            reason,
            auto_locked,
            ..
        } => {
            let lock_tag = if *auto_locked { " · 已自动锁屏" } else { "" };
            (
                "会话结束",
                p.accent_sky,
                format!(
                    "{device_name} [{route}] 时长 {}s · {reason}{lock_tag}",
                    duration_secs
                ),
            )
        }
        AuditEventKind::FileTransferred {
            device_name,
            direction,
            remote_path,
            bytes,
            ok,
            ..
        } => (
            "文件传输",
            if *ok { p.accent_cyan } else { p.accent_red },
            format!(
                "{device_name} [{direction}] {remote_path} ({}, {})",
                format_bytes_compact(*bytes),
                if *ok { "成功" } else { "失败" }
            ),
        ),
        AuditEventKind::SecurityPolicyChanged { detail } => {
            ("策略变更", p.accent_indigo, detail.clone())
        }
    }
}

fn format_bytes_compact(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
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
