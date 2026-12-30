//! In-session remote technical support UI:
//! - Controller floating annotation toolbar (red circle / arrow / freehand + color swatches)
//! - Controller floating quick-chat / link-bubble panel & auto-dismissing incoming toast bubble
//! - Host standalone always-on-top quick-chat / link-bubble window

use std::time::{Duration, Instant};

use entangle_proto::SessionChatMessage;
use iced::widget::text::Wrapping;
use iced::widget::{
    Column, Row, Space, button, column, container, mouse_area, row, rule, scrollable, text,
    text_input,
};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding, Shadow, Theme, Vector, window};

use crate::annotation::{ANNOTATION_COLOR_PRESETS, AnnotationTool};
use crate::message::Message;
use crate::ui::icons;
use crate::ui::theme::{self, UiPalette};

const MAX_CHAT_HISTORY: usize = 100;
pub const CHAT_TOAST_TTL: Duration = Duration::from_secs(10);

/// Quick one-click technical support phrases for the Controller chat panel.
const QUICK_SUPPORT_PHRASES: &[&str] = &["请看红圈位置", "请点击上方链接", "正在协助处理"];

#[derive(Debug, Clone)]
pub struct ChatEntry {
    pub from_self: bool,
    pub sender_name: String,
    pub text: String,
    pub urls: Vec<String>,
    pub received_at: Instant,
}

impl ChatEntry {
    pub fn from_wire(msg: SessionChatMessage, from_self: bool) -> Self {
        let urls = msg.urls();
        Self {
            from_self,
            sender_name: msg.sender_name,
            text: msg.text,
            urls,
            received_at: Instant::now(),
        }
    }

    pub fn age_label(&self) -> String {
        let secs = self.received_at.elapsed().as_secs();
        if secs < 15 {
            "刚刚".into()
        } else if secs < 60 {
            format!("{secs}秒前")
        } else {
            format!("{}分钟前", secs / 60)
        }
    }
}

#[derive(Debug, Default)]
pub struct SessionChatState {
    pub entries: Vec<ChatEntry>,
    pub draft: String,
    pub unread: usize,
    pub latest_toast: Option<(ChatEntry, Instant)>,
}

impl SessionChatState {
    pub fn push_self(&mut self, msg: SessionChatMessage) {
        let entry = ChatEntry::from_wire(msg, true);
        if self.entries.len() >= MAX_CHAT_HISTORY {
            self.entries.remove(0);
        }
        self.entries.push(entry);
    }

    pub fn push_peer(&mut self, msg: SessionChatMessage, panel_visible: bool) {
        let entry = ChatEntry::from_wire(msg, false);
        if self.entries.len() >= MAX_CHAT_HISTORY {
            self.entries.remove(0);
        }
        if !panel_visible {
            self.unread = self.unread.saturating_add(1);
            self.latest_toast = Some((entry.clone(), Instant::now()));
        }
        self.entries.push(entry);
    }

    pub fn mark_read(&mut self) {
        self.unread = 0;
        self.latest_toast = None;
    }

    pub fn prune_expired_toast(&mut self) {
        if let Some((_, at)) = &self.latest_toast
            && at.elapsed() >= CHAT_TOAST_TTL
        {
            self.latest_toast = None;
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.draft.clear();
        self.unread = 0;
        self.latest_toast = None;
    }
}

/// Top-center compact floating annotation control bar over the Controller video canvas.
pub fn view_annotation_bar<'a>(
    window_id: window::Id,
    active_tool: AnnotationTool,
    active_color: [u8; 4],
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let tool_btn = |tool: AnnotationTool, icon_bytes: &'static [u8]| {
        let selected = active_tool == tool;
        let ic = if selected {
            Color::WHITE
        } else {
            p.text_secondary
        };
        button(
            row![
                icons::icon(icon_bytes, 13.0, ic),
                text(tool.label())
                    .size(11.5)
                    .font(if selected {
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
        .style(if selected {
            theme::primary_button
        } else {
            theme::ghost_button
        })
        .on_press(Message::SessionSetAnnotationTool(window_id, tool))
    };

    let mut swatches = Row::new().spacing(6).align_y(Alignment::Center);
    for &(_label, rgba) in ANNOTATION_COLOR_PRESETS {
        let selected = rgba == active_color;
        let dot_color = Color::from_rgb8(rgba[0], rgba[1], rgba[2]);
        swatches = swatches.push(
            button(
                container(Space::new().width(Length::Fixed(12.0)).height(Length::Fixed(12.0)))
                    .style(move |_t: &Theme| container::Style {
                        background: Some(Background::Color(dot_color)),
                        border: Border {
                            color: if selected {
                                Color::WHITE
                            } else {
                                Color::from_rgba(1.0, 1.0, 1.0, 0.25)
                            },
                            width: if selected { 2.0 } else { 1.0 },
                            radius: 999.0.into(),
                        },
                        ..Default::default()
                    }),
            )
            .padding(2)
            .style(theme::ghost_button)
            .on_press(Message::SessionSetAnnotationColor(window_id, rgba)),
        );
    }

    let divider = || {
        container(rule::vertical(1).style(theme::rule_style))
            .height(Length::Fixed(18.0))
            .padding([0, 2])
    };

    let bar = mouse_area(
        container(
            row![
                container(Space::new().width(Length::Fixed(7.0)).height(Length::Fixed(7.0)))
                    .style(theme::status_dot_container(p.accent_red)),
                text("屏幕批注")
                    .size(11.5)
                    .font(theme::FONT_SEMIBOLD)
                    .color(p.text_primary)
                    .wrapping(Wrapping::None),
                tool_btn(AnnotationTool::Ellipse, icons::CIRCLE),
                tool_btn(AnnotationTool::Arrow, icons::ARROW_UP_RIGHT),
                tool_btn(AnnotationTool::Freehand, icons::PEN_TOOL),
                tool_btn(AnnotationTool::Eraser, icons::ERASER),
                divider(),
                swatches,
                divider(),
                button(
                    row![
                        icons::icon(icons::TRASH, 12.5, p.text_secondary),
                        text("清除").size(11.5).wrapping(Wrapping::None),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([5, 8])
                .style(theme::secondary_button)
                .on_press(Message::SessionClearAnnotations(window_id)),
                button(
                    row![
                        icons::icon(icons::CLOSE, 12.0, p.text_primary),
                        text("退出 (Esc)")
                            .size(11.5)
                            .font(theme::FONT_MEDIUM)
                            .wrapping(Wrapping::None),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([5, 9])
                .style(theme::toolbar_alert_button(p.accent_red))
                .on_press(Message::SessionToggleAnnotationMode(window_id)),
            ]
            .spacing(7)
            .align_y(Alignment::Center),
        )
        .height(Length::Shrink)
        .padding([6, 12])
        .style(theme::floating_pill_container),
    )
    .on_press(Message::SessionSetAnnotationTool(window_id, active_tool));

    let hint_str = if active_tool == AnnotationTool::Eraser {
        "按住并拖动滑过标注即可局部擦除 · 点击「清除」可清空全部标注"
    } else {
        "直接在画面上拖动绘制，双端持久同步 · 可用橡皮擦局部擦除或一键清除"
    };
    let hint = container(
        text(hint_str)
            .size(10.5)
            .color(p.text_secondary),
    )
    .height(Length::Shrink)
    .padding([3, 10])
    .style(theme::floating_pill_container);

    container(
        column![bar, hint]
            .spacing(5)
            .height(Length::Shrink)
            .align_x(Alignment::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .padding(Padding {
        top: 10.0,
        right: 12.0,
        bottom: 12.0,
        left: 12.0,
    })
    .align_x(Alignment::Center)
    .align_y(Alignment::Start)
    .into()
}

/// Controller-side floating quick-chat & link-bubble panel anchored bottom-right of the canvas.
pub fn view_controller_chat_panel<'a>(
    window_id: window::Id,
    host_name: &'a str,
    chat: &'a SessionChatState,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let header = row![
        icons::icon(icons::MESSAGE_CIRCLE, 14.5, p.accent_sky),
        column![
            text("会话快捷聊天")
                .size(12.5)
                .font(theme::FONT_SEMIBOLD)
                .color(p.text_primary),
            text(format!("与 {host_name} 双向沟通 · 支持发链接气泡"))
                .size(10.5)
                .color(p.text_secondary),
        ]
        .spacing(1)
        .width(Length::Fill),
        button(icons::icon(icons::CLOSE, 13.0, p.text_secondary))
            .padding([4, 6])
            .style(theme::ghost_button)
            .on_press(Message::SessionToggleChat(window_id)),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let messages_area = view_chat_message_list(
        &chat.entries,
        "输入消息或粘贴 https:// 链接，被控端屏幕将直接弹出气泡。",
        p,
    );

    let mut quick_row = Row::new().spacing(5).align_y(Alignment::Center);
    for &phrase in QUICK_SUPPORT_PHRASES {
        quick_row = quick_row.push(
            button(
                text(phrase)
                    .size(10.5)
                    .color(p.text_secondary)
                    .wrapping(Wrapping::None),
            )
            .padding([4, 8])
            .style(theme::chip_button(false))
            .on_press(Message::SessionChatSendQuick(
                window_id,
                phrase.to_string(),
            )),
        );
    }

    let can_send = !chat.draft.trim().is_empty();
    let mut send_btn = button(
        row![
            icons::icon(icons::SEND, 12.5, Color::WHITE),
            text("发送").size(11.5).font(theme::FONT_MEDIUM),
        ]
        .spacing(4)
        .align_y(Alignment::Center),
    )
    .padding([7, 11])
    .style(theme::primary_button);
    if can_send {
        send_btn = send_btn.on_press(Message::SessionChatSubmit(window_id));
    }

    let input_row = row![
        text_input("输入消息或粘贴 https:// 链接...", &chat.draft)
            .on_input(move |v| Message::SessionChatDraftChanged(window_id, v))
            .on_submit(Message::SessionChatSubmit(window_id))
            .size(12)
            .padding([7, 10])
            .style(theme::text_input_style)
            .width(Length::Fill),
        send_btn,
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let card = mouse_area(
        container(
            column![
                header,
                rule::horizontal(1).style(theme::rule_style),
                messages_area,
                quick_row,
                input_row,
            ]
            .spacing(8)
            .height(Length::Fill),
        )
        .width(Length::Fixed(360.0))
        .height(Length::Fixed(420.0))
        .padding(12)
        .style(theme::toolbar_popover_container),
    )
    .on_press(Message::SessionFocusChat(window_id));

    container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(14)
        .align_x(Alignment::End)
        .align_y(Alignment::End)
        .into()
}

/// Compact floating incoming chat/link toast bubble shown when Controller chat panel is closed.
pub fn view_incoming_chat_toast<'a>(
    window_id: window::Id,
    entry: &'a ChatEntry,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let mut col = Column::new()
        .spacing(6)
        .push(
            row![
                icons::icon(icons::MESSAGE_CIRCLE, 13.5, p.accent_sky),
                text(format!("{} 发来消息", entry.sender_name))
                    .size(11.5)
                    .font(theme::FONT_SEMIBOLD)
                    .color(p.accent_sky),
                Space::new().width(Length::Fill),
                button(icons::icon(icons::CLOSE, 11.5, p.text_muted))
                    .padding([2, 4])
                    .style(theme::ghost_button)
                    .on_press(Message::SessionDismissChatToast(window_id)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .push(
            text(&entry.text)
                .size(12.5)
                .color(p.text_primary),
        );

    if let Some(first_url) = entry.urls.first() {
        col = col.push(view_link_chip(first_url, p));
    }

    col = col.push(
        row![
            Space::new().width(Length::Fill),
            button(
                text("打开聊天回复")
                    .size(11.5)
                    .font(theme::FONT_MEDIUM)
                    .wrapping(Wrapping::None),
            )
            .padding([5, 10])
            .style(theme::primary_button)
            .on_press(Message::SessionToggleChat(window_id)),
        ]
        .align_y(Alignment::Center),
    );

    let card = container(col)
        .width(Length::Fixed(332.0))
        .padding(12)
        .style(theme::toolbar_popover_container);

    container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(16)
        .align_x(Alignment::End)
        .align_y(Alignment::End)
        .into()
}

/// Host-side standalone always-on-top quick-chat & link-bubble window view.
pub fn view_host_support_chat_window<'a>(
    window_id: window::Id,
    controller_name: &'a str,
    chat: &'a SessionChatState,
    can_reply: bool,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let header = row![
        container(icons::icon(icons::MESSAGE_CIRCLE, 15.0, p.accent_sky))
            .width(Length::Fixed(30.0))
            .height(Length::Fixed(30.0))
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(theme::badge_container(p.accent_sky)),
        column![
            text("远程协助快捷消息")
                .size(13)
                .font(theme::FONT_SEMIBOLD)
                .color(p.text_primary),
            text(format!("协助方：{controller_name}"))
                .size(11)
                .color(p.text_secondary),
        ]
        .spacing(1)
        .width(Length::Fill),
        button(icons::icon(icons::CLOSE, 13.5, p.text_secondary))
            .padding([5, 7])
            .style(theme::ghost_button)
            .on_press(Message::HostChatClose(window_id)),
    ]
    .spacing(9)
    .align_y(Alignment::Center);

    let messages_area = view_chat_message_list(
        &chat.entries,
        "远程协助方发送的消息与快捷链接会显示在这里，您也可以直接输入回复。",
        p,
    );

    let footer: Element<'a, Message> = if can_reply {
        let can_send = !chat.draft.trim().is_empty();
        let mut send_btn = button(
            row![
                icons::icon(icons::SEND, 12.5, Color::WHITE),
                text("回复").size(12).font(theme::FONT_MEDIUM),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        )
        .padding([8, 12])
        .style(theme::primary_button);
        if can_send {
            send_btn = send_btn.on_press(Message::HostChatSubmit);
        }

        row![
            text_input("输入回复或粘贴链接，回车发送...", &chat.draft)
                .on_input(Message::HostChatDraftChanged)
                .on_submit(Message::HostChatSubmit)
                .size(12.5)
                .padding([8, 10])
                .style(theme::text_input_style)
                .width(Length::Fill),
            send_btn,
        ]
        .spacing(7)
        .align_y(Alignment::Center)
        .into()
    } else {
        container(
            text("当前会话已断开或对端暂不支持回复")
                .size(11.5)
                .color(p.text_muted),
        )
        .padding([6, 8])
        .width(Length::Fill)
        .style(theme::inset_well_container)
        .into()
    };

    container(
        column![
            header,
            rule::horizontal(1).style(theme::rule_style),
            messages_area,
            footer,
        ]
        .spacing(10)
        .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .padding(14)
    .style(theme::root_container)
    .into()
}

fn view_chat_message_list<'a>(
    entries: &'a [ChatEntry],
    empty_hint: &'a str,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    if entries.is_empty() {
        return container(
            column![
                icons::icon(icons::MESSAGE_CIRCLE, 24.0, p.text_muted),
                text(empty_hint)
                    .size(11.5)
                    .color(p.text_secondary),
            ]
            .spacing(8)
            .align_x(Alignment::Center)
            .max_width(260.0),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(theme::inset_well_container)
        .into();
    }

    let mut list = Column::new().spacing(8).width(Length::Fill);
    for entry in entries {
        list = list.push(view_single_chat_bubble(entry, p));
    }

    container(
        scrollable(list)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::scrollable_style),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .padding(8)
    .style(theme::inset_well_container)
    .into()
}

fn view_single_chat_bubble<'a>(
    entry: &'a ChatEntry,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let from_self = entry.from_self;
    let header_line = row![
        text(if from_self { "我" } else { &entry.sender_name })
            .size(10.5)
            .font(theme::FONT_SEMIBOLD)
            .color(if from_self {
                if p.is_dark {
                    p.accent_sky
                } else {
                    p.accent_blue_deep
                }
            } else {
                p.text_secondary
            }),
        Space::new().width(Length::Fixed(6.0)),
        text(entry.age_label())
            .size(10.0)
            .color(p.text_muted),
    ]
    .align_y(Alignment::Center);

    let mut body = Column::new()
        .spacing(5)
        .push(header_line)
        .push(text(&entry.text).size(12.5).color(p.text_primary));

    for url in &entry.urls {
        body = body.push(view_link_chip(url, p));
    }

    let bg = if from_self {
        if p.is_dark {
            Color::from_rgba(0.145, 0.388, 0.922, 0.22)
        } else {
            Color::from_rgba(0.145, 0.388, 0.922, 0.12)
        }
    } else {
        p.bg_elevated
    };
    let border_col = if from_self {
        Color::from_rgba(0.220, 0.741, 0.973, 0.36)
    } else {
        p.border_subtle
    };

    let bubble = container(body)
        .padding([8, 10])
        .max_width(270.0)
        .style(move |_theme: &Theme| container::Style {
            background: Some(Background::Color(bg)),
            border: Border {
                color: border_col,
                width: 1.0,
                radius: 10.0.into(),
            },
            shadow: Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, if p.is_dark { 0.18 } else { 0.06 }),
                offset: Vector::new(0.0, 2.0),
                blur_radius: 6.0,
            },
            ..Default::default()
        });

    container(bubble)
        .width(Length::Fill)
        .align_x(if from_self {
            Alignment::End
        } else {
            Alignment::Start
        })
        .into()
}

fn view_link_chip<'a>(url: &'a str, p: &'static UiPalette) -> Element<'a, Message> {
    let display_url = compact_url_label(url, 38);
    let url_open = url.to_string();
    let url_copy = url.to_string();

    container(
        column![
            row![
                icons::icon(icons::LINK, 12.0, p.accent_sky),
                text(display_url)
                    .size(11)
                    .font(theme::FONT_MONO)
                    .color(if p.is_dark {
                        p.accent_sky
                    } else {
                        p.accent_blue_deep
                    }),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
            row![
                button(
                    row![
                        icons::icon(icons::EXTERNAL_LINK, 11.5, Color::WHITE),
                        text("打开链接")
                            .size(11)
                            .font(theme::FONT_MEDIUM)
                            .wrapping(Wrapping::None),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([4, 9])
                .style(theme::primary_button)
                .on_press(Message::SupportOpenLink(url_open)),
                button(
                    row![
                        icons::icon(icons::COPY, 11.5, p.text_secondary),
                        text("复制").size(11).wrapping(Wrapping::None),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([4, 8])
                .style(theme::secondary_button)
                .on_press(Message::CopyText {
                    value: url_copy,
                    tag: "support_link",
                    label: "链接",
                }),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        ]
        .spacing(6),
    )
    .padding([7, 9])
    .width(Length::Fill)
    .style(move |_theme: &Theme| container::Style {
        background: Some(Background::Color(if p.is_dark {
            Color::from_rgba(0.039, 0.063, 0.118, 0.72)
        } else {
            Color::from_rgba(1.0, 1.0, 1.0, 0.85)
        })),
        border: Border {
            color: Color::from_rgba(0.220, 0.741, 0.973, 0.35),
            width: 1.0,
            radius: 8.0.into(),
        },
        ..Default::default()
    })
    .into()
}

fn compact_url_label(url: &str, max_chars: usize) -> String {
    let stripped = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let count = stripped.chars().count();
    if count <= max_chars {
        stripped.to_string()
    } else {
        let prefix: String = stripped.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{prefix}…")
    }
}
