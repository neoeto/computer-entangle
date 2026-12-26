use entangle_proto::{ChromaMode, KeyMapMode, ResolutionAdaptMode, SpecialCombo};
use iced::widget::text::Wrapping;
use iced::widget::tooltip::Position;
use iced::widget::{
    Row, Space, button, column, container, mouse_area, row, rule, shader, slider, stack, text,
    tooltip,
};
use iced::{Alignment, Color, Element, Length, mouse, window};

use crate::app::SessionWindowState;
use crate::message::Message;
use crate::renderer::VideoCanvasProgram;
use crate::renderer::ime::ImeCanvas;
use crate::renderer::pipeline::ViewScaleMode;
use crate::ui::{icons, theme};

pub fn view_session<'a>(
    window_id: window::Id,
    state: &'a SessionWindowState,
) -> Element<'a, Message> {
    let displays = state.handle.displays();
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
    let stats_color = telemetry_color(telemetry.rtt_ms, telemetry.fps);
    let res_prefix = if telemetry.frame_width > 0 && telemetry.frame_height > 0 {
        format!("{}x{} · ", telemetry.frame_width, telemetry.frame_height)
    } else {
        String::new()
    };
    let chroma_suffix = if telemetry.chroma_444 { "·444" } else { "" };
    let ascii_metrics = format!(
        "{res_prefix}{:.1}ms · {:.0}fps · {:.1}M · {codec_short}{chroma_suffix}",
        telemetry.rtt_ms, telemetry.fps, telemetry.rx_mbps
    );

    let canvas: Element<'a, Message> = shader(VideoCanvasProgram {
        window_id,
        session_key: state.session_key,
        display_id: state.active_display_id,
        frame,
        scale_mode: state.scale_mode,
        pan: state.pan,
        scale_factor: state.scale_factor,
        sharpen_enabled: state.sharpen_enabled,
        remote_cursor: state.handle.remote_cursor(),
        view_only: state.view_only,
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
            container(icons::icon(icons::REFRESH, 22.0, theme::ACCENT_AMBER))
                .width(Length::Fixed(50.0))
                .height(Length::Fixed(50.0))
                .center_x(Length::Fill)
                .center_y(Length::Fill)
                .style(theme::empty_icon_container),
            text("连接已断开 · 自动恢复中")
                .size(15)
                .font(theme::FONT_SEMIBOLD)
                .color(theme::TEXT_PRIMARY),
            text(status_line)
                .size(12.5)
                .color(theme::TEXT_SECONDARY),
        ]
        .spacing(10)
        .align_x(Alignment::Center);

        if let Some(err) = &rc.last_error {
            rc_col = rc_col.push(
                text(err)
                    .size(11.5)
                    .color(Color::from_rgb(0.99, 0.72, 0.72)),
            );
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
                    icons::icon(icons::LANGUAGES, 13.0, theme::ACCENT_SKY),
                    text(&state.ime_preedit)
                        .size(13)
                        .font(theme::FONT_MEDIUM)
                        .color(theme::TEXT_PRIMARY),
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

    let canvas_area: Element<'a, Message> = {
        let base: Element<'a, Message> = ImeCanvas::new(
            window_id,
            state.ime_passthrough && !state.view_only,
            canvas_core,
        )
        .into();
        if let Some(notice) = &state.session_notice {
            let toast = container(
                row![
                    icons::icon(icons::CHECK_CIRCLE, 14.0, theme::ACCENT_GREEN),
                    text(notice).size(12).color(theme::TEXT_PRIMARY),
                ]
                .spacing(7)
                .align_y(Alignment::Center),
            )
            .padding([7, 12])
            .style(theme::floating_pill_container);
            let overlay = container(toast)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(18)
                .align_x(Alignment::End)
                .align_y(Alignment::End);
            stack![base, overlay].into()
        } else {
            base
        }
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
            if displays.len() > 1
                && !state.is_secondary_display_window
                && let Some(other) = displays.iter().find(|d| d.id != state.active_display_id)
            {
                bar = bar.push(with_tooltip(
                    button(
                        row![
                            icons::icon(icons::SPLIT_WINDOW, 12.5, theme::ACCENT_SKY),
                            text("分窗").size(11.5).wrapping(Wrapping::None),
                        ]
                        .spacing(4)
                        .align_y(Alignment::Center),
                    )
                    .padding([5, 7])
                    .style(theme::toolbar_button(false))
                    .on_press(Message::SessionPopOutDisplay(window_id, other.id)),
                    "在独立窗口同时显示另一块远端显示器（适配双屏主控双屏；也支持 Ctrl/Cmd+Alt+1..9 快捷切屏）",
                ));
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

        let scale_active = state.scale_mode != ViewScaleMode::Fit;
        bar = bar.push(with_tooltip(
            button(
                row![
                    icons::icon(
                        icons::FIT_SCREEN,
                        13.0,
                        if scale_active {
                            theme::ACCENT_SKY
                        } else {
                            theme::TEXT_SECONDARY
                        }
                    ),
                    text(state.scale_mode.label())
                        .size(12)
                        .wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 8])
            .style(theme::toolbar_button(scale_active))
            .on_press(Message::SessionCycleScaleMode(window_id)),
            "切换视图模式：等比 / 1:1 原寸（中键拖拽或边缘平移）/ 拉伸铺满",
        ));

        let adapt_active = state.adapt_mode != ResolutionAdaptMode::Native;
        bar = bar.push(with_tooltip(
            button(
                row![
                    icons::icon(
                        icons::RESOLUTION,
                        13.0,
                        if state.adapt_mode == ResolutionAdaptMode::MatchDisplay {
                            theme::ACCENT_GREEN
                        } else if adapt_active {
                            theme::ACCENT_SKY
                        } else {
                            theme::TEXT_SECONDARY
                        }
                    ),
                    text(state.adapt_mode.label())
                        .size(12)
                        .wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 8])
            .style(theme::toolbar_button(adapt_active))
            .on_press(Message::SessionCycleAdaptMode(window_id)),
            "分辨率适配：视口适配（被控端高质量预缩放）/ 匹配分辨率（临时切换被控端分辨率，断开自动恢复）/ 远端原画",
        ));

        bar = bar.push(with_tooltip(
            button(
                row![
                    icons::icon(
                        icons::SPARKLES,
                        12.5,
                        if state.sharpen_enabled {
                            theme::ACCENT_SKY
                        } else {
                            theme::TEXT_SECONDARY
                        }
                    ),
                    text("锐化").size(12).wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 7])
            .style(theme::toolbar_button(state.sharpen_enabled))
            .on_press(Message::SessionToggleSharpen(window_id)),
            "开启/关闭 GPU 自适应锐化（CAS，提升跨分辨率细小文字清晰度）",
        ));

        let is_444 = state.chroma_mode == ChromaMode::Yuv444;
        bar = bar.push(with_tooltip(
            button(
                text(state.chroma_mode.label())
                    .size(11.5)
                    .font(theme::FONT_MONO)
                    .wrapping(Wrapping::None),
            )
            .padding([5, 7])
            .style(theme::toolbar_button(is_444))
            .on_press(Message::SessionToggleChromaMode(window_id)),
            "色度模式：4:2:0 标准 / 4:4:4 锐彩（静止快速无损补帧，消除暗黑界面彩色字体发糊）",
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
                row![
                    icons::icon(
                        icons::LANGUAGES,
                        13.0,
                        if state.ime_passthrough {
                            theme::ACCENT_SKY
                        } else {
                            theme::TEXT_SECONDARY
                        }
                    ),
                    text(if state.ime_passthrough {
                        "IME"
                    } else {
                        "键码"
                    })
                    .size(12)
                    .wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 8])
            .style(theme::toolbar_button(state.ime_passthrough))
            .on_press(Message::SessionToggleImePassthrough(window_id)),
            "输入法模式：IME 直通（用本机中文/多语言输入法直传文本）/ 物理键码模式（使用远端输入法）",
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

        bar = bar.push(with_tooltip(
            button(
                row![
                    icons::icon(
                        if state.view_only {
                            icons::EYE
                        } else {
                            icons::EYE_OFF
                        },
                        12.5,
                        if state.view_only {
                            theme::ACCENT_AMBER
                        } else {
                            theme::TEXT_SECONDARY
                        }
                    ),
                    text("只读").size(11.5).wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 7])
            .style(theme::toolbar_button(state.view_only))
            .on_press(Message::SessionToggleViewOnly(window_id)),
            "只读观摩模式（开启后仅观看远端画面，不向远端发送任何键鼠操作）",
        ));

        bar = bar.push(with_tooltip(
            button(
                row![
                    icons::icon(
                        icons::SHIELD_ALERT,
                        12.5,
                        if state.privacy_mode {
                            theme::ACCENT_AMBER
                        } else {
                            theme::TEXT_SECONDARY
                        }
                    ),
                    text("隐私").size(11.5).wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 7])
            .style(theme::toolbar_button(state.privacy_mode))
            .on_press(Message::SessionTogglePrivacyMode(window_id)),
            "隐私防窥模式（黑屏遮蔽被控端物理显示器并锁定本地键鼠；断开或连按 3 次 Esc 自动恢复）",
        ));

        bar = bar.push(with_tooltip(
            button(icons::icon(icons::CAMERA, 13.5, theme::TEXT_SECONDARY))
                .padding([5, 7])
                .style(theme::toolbar_button(false))
                .on_press(Message::SessionTakeScreenshot(window_id)),
            "截取远端原画并保存到图片目录且写入剪贴板",
        ));

        let rec_elapsed = state.recording_started_at.map(|t| {
            let s = t.elapsed().as_secs();
            format!("{:02}:{:02}", s / 60, s % 60)
        });
        bar = bar.push(with_tooltip(
            button(
                row![
                    icons::icon(
                        icons::RECORD_DOT,
                        13.0,
                        if rec_elapsed.is_some() {
                            theme::ACCENT_RED
                        } else {
                            theme::TEXT_SECONDARY
                        }
                    ),
                    text(rec_elapsed.unwrap_or_else(|| "录屏".into()))
                        .size(11.5)
                        .font(if state.recording_started_at.is_some() {
                            theme::FONT_MONO_BOLD
                        } else {
                            theme::FONT_MEDIUM
                        })
                        .wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([5, 7])
            .style(theme::toolbar_button(state.recording_started_at.is_some()))
            .on_press(Message::SessionToggleRecording(window_id)),
            "零开销本地录屏（直接封装收到的 H.264/H.265 码流为标准 MP4）",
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

        let overlay = container(mouse_area(floating_pill).interaction(mouse::Interaction::Idle))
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
