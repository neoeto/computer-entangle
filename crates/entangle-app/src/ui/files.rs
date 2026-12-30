use std::path::PathBuf;

use entangle_files::TransferStatus;
use entangle_proto::TransferDirection;
use iced::widget::text::{Shaping, Wrapping};
use iced::widget::tooltip::Position;
use iced::widget::{
    Column, Row, Space, button, checkbox, column, container, mouse_area, progress_bar, row, rule,
    scrollable, stack, text, text_input, tooltip,
};
use iced::{Alignment, Color, Element, Length, Padding, mouse, window};

use crate::app::{FileActionDialog, FilesWindowState};
use crate::message::Message;
use crate::path_complete::PathDropdownState;
use crate::ui::icons;
use crate::ui::theme::{self, UiPalette};

const SIZE_COL_WIDTH: f32 = 72.0;
const ACTION_COL_WIDTH: f32 = 86.0;

pub fn view_files<'a>(
    window_id: window::Id,
    state: &'a FilesWindowState,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let shortcut_hint = if cfg!(target_os = "macos") {
        "Esc / ⌘W 关闭"
    } else {
        "Esc / Ctrl+W 关闭"
    };

    let telemetry = state.handle.telemetry();
    let route_short = match telemetry.route {
        Some(entangle_transport::TransportRouteKind::LanDirect) => "LAN",
        Some(entangle_transport::TransportRouteKind::WanP2pDirect) => "P2P",
        Some(entangle_transport::TransportRouteKind::WanRelayed) => "中继",
        None => "连接中",
    };

    let mut header_row = row![
        icons::icon(icons::FOLDER, 16.0, p.accent_sky),
        text("文件传输")
            .size(14)
            .font(theme::FONT_SEMIBOLD)
            .color(p.text_primary)
            .wrapping(Wrapping::None),
        container(
            row![
                text(&state.handle.host_name)
                    .size(11.5)
                    .font(theme::FONT_MEDIUM)
                    .color(p.text_primary)
                    .wrapping(Wrapping::None)
                    .shaping(Shaping::Advanced),
                text(format!("({})", state.handle.host_device_id))
                    .size(11.5)
                    .font(theme::FONT_MONO)
                    .color(p.text_secondary)
                    .wrapping(Wrapping::None),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        )
        .padding([3, 9])
        .style(theme::neutral_pill_container),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    if state.handle.is_headless() {
        let badge_label = if telemetry.rtt_ms > 0.0 {
            format!("免画面直连 · {route_short} · {:.1}ms", telemetry.rtt_ms)
        } else {
            format!("免画面直连 · {route_short}")
        };
        header_row = header_row.push(
            container(
                text(badge_label)
                    .size(11)
                    .font(theme::FONT_MEDIUM)
                    .wrapping(Wrapping::None),
            )
            .padding([3, 9])
            .style(theme::badge_container(p.accent_green)),
        );
    }

    header_row = header_row.push(Space::new().width(Length::Fill));

    if state.handle.supports_terminal() {
        let cwd = (!state.remote_dir.is_empty()).then(|| state.remote_dir.clone());
        header_row = header_row.push(
            tooltip(
                button(
                    row![
                        icons::icon(icons::TERMINAL, 13.0, p.accent_cyan),
                        text("远程终端")
                            .size(12)
                            .font(theme::FONT_MEDIUM)
                            .wrapping(Wrapping::None),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center),
                )
                .padding([5, 11])
                .style(theme::secondary_button)
                .on_press(Message::FilesOpenTerminal { window_id, cwd }),
                container(
                    text("复用当前加密连接，在远端当前目录打开轻量终端")
                        .size(11.5)
                        .color(p.text_primary),
                )
                .padding([5, 9])
                .style(theme::tooltip_container),
                Position::Bottom,
            )
            .gap(6),
        );
    }

    header_row = header_row
        .push(
            text(shortcut_hint)
                .size(11)
                .color(p.text_muted)
                .wrapping(Wrapping::None),
        )
        .push(
            button(
                row![
                    icons::icon(icons::CLOSE, 13.0, p.text_danger_ghost),
                    text(if state.handle.is_headless() {
                        "断开关闭"
                    } else {
                        "关闭"
                    })
                    .size(12)
                    .font(theme::FONT_SEMIBOLD)
                    .wrapping(Wrapping::None),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([5, 12])
            .style(theme::danger_ghost_button)
            .on_press(Message::FilesClose(window_id)),
        );

    let header_bar = container(header_row)
        .padding([8, 16])
        .width(Length::Fill)
        .style(theme::toolbar_container);

    let local_pane = view_local_pane(window_id, state, p);
    let remote_pane = view_remote_pane(window_id, state, p);
    let queue_pane = view_transfer_queue(window_id, state, p);

    let body = column![
        row![local_pane, remote_pane]
            .spacing(14)
            .height(Length::FillPortion(3)),
        queue_pane,
    ]
    .spacing(14)
    .padding(16)
    .height(Length::Fill);

    container(column![header_bar, body].height(Length::Fill))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::root_container)
        .into()
}

fn view_local_pane<'a>(
    window_id: window::Id,
    state: &'a FilesWindowState,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let current_path_str = state.local_dir.to_string_lossy().into_owned();
    let active_root = best_matching_root(&current_path_str, &state.local_roots);

    let mut roots_row = Row::new().spacing(6).align_y(Alignment::Center);
    for root in &state.local_roots {
        let path = PathBuf::from(&root.path);
        let is_active = active_root == Some(root.path.as_str());
        roots_row = roots_row.push(
            button(
                text(&root.name)
                    .size(11.5)
                    .font(if is_active {
                        theme::FONT_SEMIBOLD
                    } else {
                        theme::FONT_MEDIUM
                    })
                    .wrapping(Wrapping::None)
                    .shaping(Shaping::Advanced),
            )
            .padding([4, 10])
            .style(theme::chip_button(is_active))
            .on_press(Message::FilesLocalNavigate(window_id, path)),
        );
    }

    let sel_count = state.selected_local.len();
    let all_selected =
        !state.local_entries.is_empty() && sel_count == state.local_entries.len();

    let mut action_bar = row![
        button(
            row![
                icons::icon(icons::FOLDER_PLUS, 12.5, p.text_secondary),
                text("新建").size(11.5).wrapping(Wrapping::None),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        )
        .padding([4, 9])
        .style(theme::secondary_button)
        .on_press(Message::FilesPromptCreateDir {
            window_id,
            is_remote: false,
        }),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    if sel_count == 1 {
        action_bar = action_bar.push(
            button(
                row![
                    icons::icon(icons::EDIT, 12.0, p.text_secondary),
                    text("重命名").size(11.5).wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 9])
            .style(theme::secondary_button)
            .on_press(Message::FilesPromptRename {
                window_id,
                is_remote: false,
            }),
        );
    }
    if sel_count > 0 {
        action_bar = action_bar.push(
            button(
                row![
                    icons::icon(icons::TRASH, 12.0, p.accent_red),
                    text(format!("删除({sel_count})"))
                        .size(11.5)
                        .wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 9])
            .style(theme::danger_ghost_button)
            .on_press(Message::FilesPromptDelete {
                window_id,
                is_remote: false,
            }),
        );
        action_bar = action_bar.push(Space::new().width(Length::Fill));
        action_bar = action_bar.push(
            button(
                row![
                    icons::icon(icons::UPLOAD, 12.0, Color::WHITE),
                    text(format!("批量上传({sel_count})"))
                        .size(11.5)
                        .font(theme::FONT_MEDIUM)
                        .wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 10])
            .style(theme::primary_button)
            .on_press(Message::FilesUploadBatch(window_id)),
        );
    }

    let mut list = Column::new().spacing(2);
    if let Some(err) = &state.local_error {
        list = list.push(error_alert(err, p));
    }
    if state.local_entries.is_empty() {
        list = list.push(
            container(text("此目录为空").size(12.5).color(p.text_muted))
                .width(Length::Fill)
                .padding([32, 0])
                .center_x(Length::Fill),
        );
    } else {
        for (idx, entry) in state.local_entries.iter().enumerate() {
            let entry_path = PathBuf::from(&entry.path);
            let is_checked = state.selected_local.contains(&entry_path);
            let toggle_path = entry_path.clone();

            let (entry_icon, size_str, action_btns): (
                Element<'_, Message>,
                String,
                Element<'_, Message>,
            ) = if entry.is_dir {
                (
                    icons::icon(icons::FOLDER, 16.0, p.accent_amber),
                    "目录".to_string(),
                    button(
                        row![
                            icons::icon(icons::UPLOAD, 12.0, Color::WHITE),
                            text("上传")
                                .size(11.5)
                                .font(theme::FONT_MEDIUM)
                                .wrapping(Wrapping::None),
                        ]
                        .spacing(4)
                        .align_y(Alignment::Center),
                    )
                    .padding([4, 10])
                    .style(theme::primary_button)
                    .on_press(Message::FilesUpload {
                        window_id,
                        local_path: entry_path.clone(),
                    })
                    .into(),
                )
            } else {
                (
                    icons::icon(icons::FILE, 15.5, p.accent_sky),
                    format_bytes(entry.size),
                    button(
                        row![
                            icons::icon(icons::UPLOAD, 12.0, Color::WHITE),
                            text("上传")
                                .size(11.5)
                                .font(theme::FONT_MEDIUM)
                                .wrapping(Wrapping::None),
                        ]
                        .spacing(4)
                        .align_y(Alignment::Center),
                    )
                    .padding([4, 10])
                    .style(theme::primary_button)
                    .on_press(Message::FilesUpload {
                        window_id,
                        local_path: entry_path.clone(),
                    })
                    .into(),
                )
            };

            let name_cell = clipped_entry_name(
                &entry.name,
                entry_icon,
                entry.is_dir,
                move || Message::FilesLocalNavigate(window_id, entry_path.clone()),
                p,
            );

            list = list.push(
                container(
                    row![
                        checkbox(is_checked)
                            .size(15)
                            .style(theme::checkbox_style)
                            .on_toggle(move |_| {
                                Message::FilesToggleSelectLocal(window_id, toggle_path.clone())
                            }),
                        name_cell,
                        text(size_str)
                            .size(11.5)
                            .font(theme::FONT_MONO)
                            .color(p.text_secondary)
                            .wrapping(Wrapping::None)
                            .width(Length::Fixed(SIZE_COL_WIDTH))
                            .align_x(Alignment::End),
                        container(action_btns)
                            .width(Length::Fixed(ACTION_COL_WIDTH))
                            .align_x(Alignment::End),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .padding([6, 10])
                .width(Length::Fill)
                .style(theme::list_row_container(idx % 2 == 1)),
            );
        }
    }

    let local_dd_open = state.local_path_dropdown.open;
    let path_bar = row![
        text_input("输入本地路径 (Tab 补全 · 支持 ~/)", &state.local_path_input)
            .id(state.local_path_input_id.clone())
            .on_input(move |v| Message::FilesLocalPathInputChanged(window_id, v))
            .on_submit(Message::FilesLocalPathSubmit(window_id))
            .size(12)
            .padding([6, 10])
            .style(theme::text_input_style)
            .width(Length::Fill),
        tooltip(
            button(icons::icon(
                if local_dd_open {
                    icons::CHEVRON_UP
                } else {
                    icons::CHEVRON_DOWN
                },
                13.0,
                if local_dd_open {
                    p.accent_sky
                } else {
                    p.text_secondary
                },
            ))
            .padding([6, 8])
            .style(theme::toolbar_button(local_dd_open))
            .on_press(Message::FilesTogglePathDropdown {
                window_id,
                is_remote: false,
            }),
            container(
                text("展开/收起下一级文件夹列表（输入时也可按 Tab 自动补全）")
                    .size(11.5)
                    .color(p.text_primary),
            )
            .padding([5, 9])
            .style(theme::tooltip_container),
            Position::Bottom,
        )
        .gap(6),
        button(
            text("前往")
                .size(11.5)
                .font(theme::FONT_MEDIUM)
                .wrapping(Wrapping::None),
        )
        .padding([6, 11])
        .style(theme::secondary_button)
        .on_press(Message::FilesLocalPathSubmit(window_id)),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let mut below_col = column![action_bar].spacing(8).height(Length::Fill);

    if let Some(dialog) = &state.dialog
        && !dialog.is_remote()
    {
        below_col = below_col.push(view_inline_dialog(window_id, dialog, p));
    }

    below_col = below_col
        .push(table_header(
            all_selected,
            Message::FilesToggleSelectAllLocal(window_id),
            p,
        ))
        .push(rule::horizontal(1).style(theme::rule_style))
        .push(
            scrollable(list)
                .direction(theme::slim_scrollbar())
                .style(theme::scrollable_style)
                .height(Length::Fill),
        );

    let below_area: Element<'a, Message> = if local_dd_open {
        let backdrop = mouse_area(
            container(Space::new())
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .on_press(Message::FilesClosePathDropdown(window_id))
        .on_right_press(Message::FilesClosePathDropdown(window_id))
        .interaction(mouse::Interaction::Idle);
        stack![
            below_col,
            backdrop,
            view_path_dropdown(window_id, false, &state.local_path_dropdown, p),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    } else {
        below_col.into()
    };

    let content = column![
        row![
            icons::icon(icons::HARD_DRIVE, 16.0, p.accent_sky),
            text("本地文件")
                .size(15)
                .font(theme::FONT_SEMIBOLD)
                .color(p.text_primary)
                .wrapping(Wrapping::None),
            container(
                text(state.local_entries.len().to_string())
                    .size(11)
                    .font(theme::FONT_MONO_BOLD)
                    .wrapping(Wrapping::None),
            )
            .padding([1, 7])
            .style(theme::count_chip_container(false)),
            Space::new().width(Length::Fill),
            button(
                row![
                    icons::icon(icons::ARROW_UP, 12.0, p.text_secondary),
                    text("上级").size(11.5).wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 10])
            .style(theme::secondary_button)
            .on_press(Message::FilesLocalUp(window_id)),
            button(
                row![
                    icons::icon(icons::REFRESH, 12.0, p.text_secondary),
                    text("刷新").size(11.5).wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 10])
            .style(theme::secondary_button)
            .on_press(Message::FilesLocalRefresh(window_id)),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        scrollable(roots_row)
            .direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new().width(4).scroller_width(4),
            ))
            .style(theme::scrollable_style)
            .width(Length::Fill),
        path_bar,
        below_area,
    ]
    .spacing(8);

    container(content)
        .padding(14)
        .width(Length::FillPortion(1))
        .height(Length::Fill)
        .style(theme::card_container)
        .into()
}

fn view_remote_pane<'a>(
    window_id: window::Id,
    state: &'a FilesWindowState,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let active_root = best_matching_root(&state.remote_dir, &state.remote_roots);

    let mut roots_row = Row::new().spacing(6).align_y(Alignment::Center);
    for root in &state.remote_roots {
        let is_active = active_root == Some(root.path.as_str());
        roots_row = roots_row.push(
            button(
                text(&root.name)
                    .size(11.5)
                    .font(if is_active {
                        theme::FONT_SEMIBOLD
                    } else {
                        theme::FONT_MEDIUM
                    })
                    .wrapping(Wrapping::None)
                    .shaping(Shaping::Advanced),
            )
            .padding([4, 10])
            .style(theme::chip_button(is_active))
            .on_press(Message::FilesRemoteNavigate(window_id, root.path.clone())),
        );
    }

    let sel_count = state.selected_remote.len();
    let all_selected =
        !state.remote_entries.is_empty() && sel_count == state.remote_entries.len();

    let mut action_bar = row![
        button(
            row![
                icons::icon(icons::FOLDER_PLUS, 12.5, p.text_secondary),
                text("新建").size(11.5).wrapping(Wrapping::None),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        )
        .padding([4, 9])
        .style(theme::secondary_button)
        .on_press(Message::FilesPromptCreateDir {
            window_id,
            is_remote: true,
        }),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    if sel_count == 1 {
        action_bar = action_bar.push(
            button(
                row![
                    icons::icon(icons::EDIT, 12.0, p.text_secondary),
                    text("重命名").size(11.5).wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 9])
            .style(theme::secondary_button)
            .on_press(Message::FilesPromptRename {
                window_id,
                is_remote: true,
            }),
        );
    }
    if sel_count > 0 {
        action_bar = action_bar.push(
            button(
                row![
                    icons::icon(icons::TRASH, 12.0, p.accent_red),
                    text(format!("删除({sel_count})"))
                        .size(11.5)
                        .wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 9])
            .style(theme::danger_ghost_button)
            .on_press(Message::FilesPromptDelete {
                window_id,
                is_remote: true,
            }),
        );
        action_bar = action_bar.push(Space::new().width(Length::Fill));
        action_bar = action_bar.push(
            button(
                row![
                    icons::icon(icons::DOWNLOAD, 12.0, Color::WHITE),
                    text(format!("批量下载({sel_count})"))
                        .size(11.5)
                        .font(theme::FONT_MEDIUM)
                        .wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 10])
            .style(theme::primary_button)
            .on_press(Message::FilesDownloadBatch(window_id)),
        );
    }

    let mut list = Column::new().spacing(2);
    if let Some(err) = &state.remote_error {
        list = list.push(error_alert(err, p));
    } else if state.remote_entries.is_empty() {
        let empty_msg = if state.remote_dir.is_empty() {
            "正在读取远端目录..."
        } else {
            "此目录为空"
        };
        list = list.push(
            container(text(empty_msg).size(12.5).color(p.text_muted))
                .width(Length::Fill)
                .padding([32, 0])
                .center_x(Length::Fill),
        );
    }

    for (idx, entry) in state.remote_entries.iter().enumerate() {
        let is_checked = state.selected_remote.contains(&entry.path);
        let toggle_path = entry.path.clone();
        let nav_path = entry.path.clone();

        let (entry_icon, size_str, action_btns): (
            Element<'_, Message>,
            String,
            Element<'_, Message>,
        ) = if entry.is_dir {
            (
                icons::icon(icons::FOLDER, 16.0, p.accent_amber),
                "目录".to_string(),
                button(
                    row![
                        icons::icon(icons::DOWNLOAD, 12.0, Color::WHITE),
                        text("下载")
                            .size(11.5)
                            .font(theme::FONT_MEDIUM)
                            .wrapping(Wrapping::None),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([4, 10])
                .style(theme::primary_button)
                .on_press(Message::FilesDownload {
                    window_id,
                    remote_entry: entry.clone(),
                })
                .into(),
            )
        } else {
            (
                icons::icon(icons::FILE, 15.5, p.accent_sky),
                format_bytes(entry.size),
                button(
                    row![
                        icons::icon(icons::DOWNLOAD, 12.0, Color::WHITE),
                        text("下载")
                            .size(11.5)
                            .font(theme::FONT_MEDIUM)
                            .wrapping(Wrapping::None),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([4, 10])
                .style(theme::primary_button)
                .on_press(Message::FilesDownload {
                    window_id,
                    remote_entry: entry.clone(),
                })
                .into(),
            )
        };

        let name_cell = clipped_entry_name(
            &entry.name,
            entry_icon,
            entry.is_dir,
            move || Message::FilesRemoteNavigate(window_id, nav_path.clone()),
            p,
        );

        list = list.push(
            container(
                row![
                    checkbox(is_checked)
                        .size(15)
                        .style(theme::checkbox_style)
                        .on_toggle(move |_| {
                            Message::FilesToggleSelectRemote(window_id, toggle_path.clone())
                        }),
                    name_cell,
                    text(size_str)
                        .size(11.5)
                        .font(theme::FONT_MONO)
                        .color(p.text_secondary)
                        .wrapping(Wrapping::None)
                        .width(Length::Fixed(SIZE_COL_WIDTH))
                        .align_x(Alignment::End),
                    container(action_btns)
                        .width(Length::Fixed(ACTION_COL_WIDTH))
                        .align_x(Alignment::End),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([6, 10])
            .width(Length::Fill)
            .style(theme::list_row_container(idx % 2 == 1)),
        );
    }

    let remote_placeholder = if state.remote_dir.is_empty() {
        "正在读取远端目录..."
    } else {
        "输入远端路径 (Tab 补全 · 支持 ~/)"
    };
    let remote_dd_open = state.remote_path_dropdown.open;
    let path_bar = row![
        text_input(remote_placeholder, &state.remote_path_input)
            .id(state.remote_path_input_id.clone())
            .on_input(move |v| Message::FilesRemotePathInputChanged(window_id, v))
            .on_submit(Message::FilesRemotePathSubmit(window_id))
            .size(12)
            .padding([6, 10])
            .style(theme::text_input_style)
            .width(Length::Fill),
        tooltip(
            button(icons::icon(
                if remote_dd_open {
                    icons::CHEVRON_UP
                } else {
                    icons::CHEVRON_DOWN
                },
                13.0,
                if remote_dd_open {
                    p.accent_cyan
                } else {
                    p.text_secondary
                },
            ))
            .padding([6, 8])
            .style(theme::toolbar_button(remote_dd_open))
            .on_press(Message::FilesTogglePathDropdown {
                window_id,
                is_remote: true,
            }),
            container(
                text("展开/收起远端下一级文件夹列表（输入时也可按 Tab 自动补全）")
                    .size(11.5)
                    .color(p.text_primary),
            )
            .padding([5, 9])
            .style(theme::tooltip_container),
            Position::Bottom,
        )
        .gap(6),
        button(
            text("前往")
                .size(11.5)
                .font(theme::FONT_MEDIUM)
                .wrapping(Wrapping::None),
        )
        .padding([6, 11])
        .style(theme::secondary_button)
        .on_press(Message::FilesRemotePathSubmit(window_id)),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let mut below_col = column![action_bar].spacing(8).height(Length::Fill);

    if let Some(dialog) = &state.dialog
        && dialog.is_remote()
    {
        below_col = below_col.push(view_inline_dialog(window_id, dialog, p));
    }

    below_col = below_col
        .push(table_header(
            all_selected,
            Message::FilesToggleSelectAllRemote(window_id),
            p,
        ))
        .push(rule::horizontal(1).style(theme::rule_style))
        .push(
            scrollable(list)
                .direction(theme::slim_scrollbar())
                .style(theme::scrollable_style)
                .height(Length::Fill),
        );

    let below_area: Element<'a, Message> = if remote_dd_open {
        let backdrop = mouse_area(
            container(Space::new())
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .on_press(Message::FilesClosePathDropdown(window_id))
        .on_right_press(Message::FilesClosePathDropdown(window_id))
        .interaction(mouse::Interaction::Idle);
        stack![
            below_col,
            backdrop,
            view_path_dropdown(window_id, true, &state.remote_path_dropdown, p),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    } else {
        below_col.into()
    };

    let content = column![
        row![
            icons::icon(icons::GLOBE, 16.0, p.accent_cyan),
            container(
                text(format!("远端文件 ({})", state.handle.host_name))
                    .size(15)
                    .font(theme::FONT_SEMIBOLD)
                    .color(p.text_primary)
                    .wrapping(Wrapping::None)
                    .shaping(Shaping::Advanced),
            )
            .clip(true),
            container(
                text(state.remote_entries.len().to_string())
                    .size(11)
                    .font(theme::FONT_MONO_BOLD)
                    .wrapping(Wrapping::None),
            )
            .padding([1, 7])
            .style(theme::count_chip_container(false)),
            Space::new().width(Length::Fill),
            button(
                row![
                    icons::icon(icons::ARROW_UP, 12.0, p.text_secondary),
                    text("上级").size(11.5).wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 10])
            .style(theme::secondary_button)
            .on_press(Message::FilesRemoteUp(window_id)),
            button(
                row![
                    icons::icon(icons::REFRESH, 12.0, p.text_secondary),
                    text("刷新").size(11.5).wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 10])
            .style(theme::secondary_button)
            .on_press(Message::FilesRemoteRefresh(window_id)),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        scrollable(roots_row)
            .direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new().width(4).scroller_width(4),
            ))
            .style(theme::scrollable_style)
            .width(Length::Fill),
        path_bar,
        below_area,
    ]
    .spacing(8);

    container(content)
        .padding(14)
        .width(Length::FillPortion(1))
        .height(Length::Fill)
        .style(theme::card_container)
        .into()
}

/// Floating subdirectory autocomplete dropdown anchored directly below the address bar.
fn view_path_dropdown<'a>(
    window_id: window::Id,
    is_remote: bool,
    dropdown: &'a PathDropdownState,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let body: Element<'a, Message> = if dropdown.loading {
        container(
            text("正在读取远端下级文件夹...")
                .size(11.5)
                .color(p.text_secondary),
        )
        .width(Length::Fill)
        .padding([14, 10])
        .center_x(Length::Fill)
        .into()
    } else if dropdown.suggestions.is_empty() {
        container(
            text("无匹配的下一级文件夹")
                .size(11.5)
                .color(p.text_muted),
        )
        .width(Length::Fill)
        .padding([14, 10])
        .center_x(Length::Fill)
        .into()
    } else {
        let mut items = Column::new().spacing(2).width(Length::Fill);
        for (idx, item) in dropdown.suggestions.iter().enumerate() {
            let is_highlighted = dropdown.highlighted == Some(idx);
            let nav_path = item.nav_path.clone();
            let input_path = item.input_path.clone();

            let mut row_content = row![
                icons::icon(icons::FOLDER, 14.0, p.accent_amber),
                container(
                    text(&item.name)
                        .size(12)
                        .font(if is_highlighted {
                            theme::FONT_SEMIBOLD
                        } else {
                            theme::FONT_MEDIUM
                        })
                        .color(p.text_primary)
                        .wrapping(Wrapping::None)
                        .shaping(Shaping::Advanced),
                )
                .width(Length::Fill)
                .clip(true),
            ]
            .spacing(7)
            .align_y(Alignment::Center);

            if is_highlighted {
                row_content = row_content.push(
                    text(if dropdown.keyboard_selected {
                        "Tab / Enter"
                    } else {
                        "Tab"
                    })
                    .size(10)
                    .font(theme::FONT_MONO)
                    .color(p.text_muted)
                    .wrapping(Wrapping::None),
                );
            }

            items = items.push(
                button(row_content)
                    .width(Length::Fill)
                    .padding([5, 8])
                    .style(move |t, s| {
                        if is_highlighted {
                            theme::toolbar_button(true)(t, s)
                        } else {
                            theme::ghost_button(t, s)
                        }
                    })
                    .on_press(Message::FilesSelectPathSuggestion {
                        window_id,
                        is_remote,
                        nav_path,
                        input_path,
                    }),
            );
        }

        scrollable(items)
            .direction(theme::slim_scrollbar())
            .style(theme::scrollable_style)
            .height(Length::Shrink)
            .into()
    };

    let footer = row![
        text("Tab 补全 · ↑↓ 选择 · 点击直达 · Esc 关闭")
            .size(10)
            .color(p.text_muted)
            .wrapping(Wrapping::None),
        Space::new().width(Length::Fill),
        text(format!("{} 项", dropdown.suggestions.len()))
            .size(10)
            .font(theme::FONT_MONO)
            .color(p.text_muted)
            .wrapping(Wrapping::None),
    ]
    .align_y(Alignment::Center);

    let card = container(
        column![
            container(body).max_height(216.0).width(Length::Fill),
            rule::horizontal(1).style(theme::rule_style),
            footer,
        ]
        .spacing(6),
    )
    .width(Length::Fill)
    .padding([6, 8])
    .style(theme::toolbar_popover_container);

    // Swallow clicks inside the dropdown body so clicking padding/scrollbar never dismisses it
    let guarded = mouse_area(card)
        .on_press(Message::NoOp)
        .on_right_press(Message::NoOp)
        .interaction(mouse::Interaction::Idle);

    container(guarded)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding {
            top: 0.0,
            right: 48.0,
            bottom: 8.0,
            left: 0.0,
        })
        .align_x(Alignment::Start)
        .align_y(Alignment::Start)
        .into()
}

/// Render an icon + clipped single-line filename cell that never bleeds into the size/action
/// columns, uses full `Shaping::Advanced` for CJK/Unicode, supports single-click navigation for
/// directories, and reveals the complete name in a hover tooltip when long.
fn clipped_entry_name<'a>(
    name: &'a str,
    icon: Element<'a, Message>,
    is_dir: bool,
    on_open: impl Fn() -> Message,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let label = container(
        text(name)
            .size(13)
            .color(p.text_primary)
            .wrapping(Wrapping::None)
            .shaping(Shaping::Advanced),
    )
    .width(Length::Fill)
    .clip(true);

    let name_with_tip: Element<'a, Message> = if name.chars().count() > 16 {
        tooltip(
            label,
            container(
                text(name)
                    .size(11.5)
                    .color(p.text_primary)
                    .shaping(Shaping::Advanced),
            )
            .max_width(420.0)
            .padding([5, 9])
            .style(theme::tooltip_container),
            Position::Top,
        )
        .gap(4)
        .into()
    } else {
        label.into()
    };

    let content = row![icon, name_with_tip]
        .spacing(8)
        .width(Length::Fill)
        .align_y(Alignment::Center);

    if is_dir {
        mouse_area(content)
            .on_press(on_open())
            .interaction(mouse::Interaction::Pointer)
            .into()
    } else {
        content.into()
    }
}

fn view_inline_dialog<'a>(
    window_id: window::Id,
    dialog: &'a FileActionDialog,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    match dialog {
        FileActionDialog::CreateDir { name, .. } => container(
            row![
                icons::icon(icons::FOLDER_PLUS, 14.0, p.accent_sky),
                text_input("输入新文件夹名称...", name)
                    .on_input(move |v| Message::FilesDialogInputChanged(window_id, v))
                    .on_submit(Message::FilesDialogConfirm(window_id))
                    .size(12.5)
                    .padding([5, 9])
                    .style(theme::text_input_style)
                    .width(Length::Fill),
                button(
                    text("创建")
                        .size(11.5)
                        .font(theme::FONT_MEDIUM)
                        .wrapping(Wrapping::None),
                )
                .padding([5, 11])
                .style(theme::primary_button)
                .on_press(Message::FilesDialogConfirm(window_id)),
                button(text("取消").size(11.5).wrapping(Wrapping::None))
                    .padding([5, 9])
                    .style(theme::secondary_button)
                    .on_press(Message::FilesDialogCancel(window_id)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([7, 10])
        .width(Length::Fill)
        .style(theme::alert_card_container(p.accent_blue))
        .into(),
        FileActionDialog::Rename { new_name, .. } => container(
            row![
                icons::icon(icons::EDIT, 14.0, p.accent_sky),
                text_input("输入新名称...", new_name)
                    .on_input(move |v| Message::FilesDialogInputChanged(window_id, v))
                    .on_submit(Message::FilesDialogConfirm(window_id))
                    .size(12.5)
                    .padding([5, 9])
                    .style(theme::text_input_style)
                    .width(Length::Fill),
                button(
                    text("重命名")
                        .size(11.5)
                        .font(theme::FONT_MEDIUM)
                        .wrapping(Wrapping::None),
                )
                .padding([5, 11])
                .style(theme::primary_button)
                .on_press(Message::FilesDialogConfirm(window_id)),
                button(text("取消").size(11.5).wrapping(Wrapping::None))
                    .padding([5, 9])
                    .style(theme::secondary_button)
                    .on_press(Message::FilesDialogCancel(window_id)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([7, 10])
        .width(Length::Fill)
        .style(theme::alert_card_container(p.accent_blue))
        .into(),
        FileActionDialog::ConfirmDelete { targets, .. } => {
            let summary = if targets.len() == 1 {
                format!("确认永久删除「{}」？", targets[0].1)
            } else {
                format!("确认永久删除已选中的 {} 个项目？", targets.len())
            };
            container(
                row![
                    icons::icon(icons::ALERT_TRIANGLE, 14.0, p.accent_red),
                    text(summary)
                        .size(12)
                        .color(p.text_error)
                        .shaping(Shaping::Advanced)
                        .width(Length::Fill),
                    button(
                        text("确认删除")
                            .size(11.5)
                            .font(theme::FONT_SEMIBOLD)
                            .wrapping(Wrapping::None),
                    )
                    .padding([5, 11])
                    .style(theme::danger_button)
                    .on_press(Message::FilesDialogConfirm(window_id)),
                    button(text("取消").size(11.5).wrapping(Wrapping::None))
                        .padding([5, 9])
                        .style(theme::secondary_button)
                        .on_press(Message::FilesDialogCancel(window_id)),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([7, 10])
            .width(Length::Fill)
            .style(theme::alert_card_container(p.accent_red))
            .into()
        }
    }
}

fn error_alert<'a>(err: &'a str, p: &'static UiPalette) -> Element<'a, Message> {
    container(
        row![
            icons::icon(icons::ALERT_TRIANGLE, 14.0, p.accent_red),
            text(err)
                .size(12)
                .color(p.text_error)
                .shaping(Shaping::Advanced),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .padding([8, 10])
    .width(Length::Fill)
    .style(theme::alert_card_container(p.accent_red))
    .into()
}

fn view_transfer_queue<'a>(
    window_id: window::Id,
    state: &'a FilesWindowState,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let mut rows = Column::new().spacing(8);
    if state.transfers.is_empty() {
        rows = rows.push(
            container(
                text("暂无文件传输任务。支持点击进入目录、地址栏回车跳转、勾选批量传输及拖拽上传。")
                    .size(12.5)
                    .color(p.text_muted),
            )
            .width(Length::Fill)
            .padding([24, 8])
            .center_x(Length::Fill),
        );
    } else {
        for task in &state.transfers {
            let (dir_label, dir_color) = match task.direction {
                TransferDirection::Upload => ("上传", p.accent_cyan),
                TransferDirection::Download => ("下载", p.accent_green),
            };
            let pct = if task.total_bytes > 0 {
                (task.bytes_done as f32 / task.total_bytes as f32).clamp(0.0, 1.0)
            } else if task.status == TransferStatus::Completed {
                1.0
            } else {
                0.0
            };
            let (status_str, status_color, bar_color) = match &task.status {
                TransferStatus::Running => (
                    format!(
                        "{:.1}% · {}/s",
                        pct * 100.0,
                        format_bytes(task.speed_bytes_per_sec)
                    ),
                    p.text_secondary,
                    dir_color,
                ),
                TransferStatus::Completed => (
                    "已完成 · BLAKE3 校验通过".into(),
                    p.accent_green,
                    p.accent_green,
                ),
                TransferStatus::Cancelled => (
                    "已取消 · 保留 .part 断点".into(),
                    p.accent_amber,
                    p.accent_amber,
                ),
                TransferStatus::Failed(e) => {
                    (format!("失败: {e}"), p.accent_red, p.accent_red)
                }
            };

            let status_el = if matches!(task.status, TransferStatus::Running) {
                text(status_str)
                    .size(11.5)
                    .font(theme::FONT_MONO)
                    .color(status_color)
                    .wrapping(Wrapping::None)
                    .width(Length::Fixed(185.0))
                    .align_x(Alignment::End)
            } else {
                text(status_str)
                    .size(11.5)
                    .color(status_color)
                    .wrapping(Wrapping::None)
                    .shaping(Shaping::Advanced)
                    .width(Length::Fixed(185.0))
                    .align_x(Alignment::End)
            };

            let file_name_cell = container(
                text(&task.file_name)
                    .size(12.5)
                    .font(theme::FONT_MEDIUM)
                    .color(p.text_primary)
                    .wrapping(Wrapping::None)
                    .shaping(Shaping::Advanced),
            )
            .width(Length::FillPortion(2))
            .clip(true);

            let mut item_row = row![
                container(
                    text(dir_label)
                        .size(11)
                        .font(theme::FONT_SEMIBOLD)
                        .wrapping(Wrapping::None),
                )
                .padding([2, 8])
                .style(theme::badge_container(dir_color)),
                file_name_cell,
                progress_bar(0.0..=1.0, pct)
                    .girth(6.0)
                    .length(Length::FillPortion(3))
                    .style(theme::progress_bar_style(bar_color)),
                status_el,
            ]
            .spacing(12)
            .align_y(Alignment::Center);

            if task.status == TransferStatus::Running {
                item_row = item_row.push(
                    button(
                        text("取消")
                            .size(11)
                            .font(theme::FONT_MEDIUM)
                            .wrapping(Wrapping::None),
                    )
                    .padding([3, 10])
                    .style(theme::danger_ghost_button)
                    .on_press(Message::FilesCancelTransfer(window_id, task.transfer_id)),
                );
            }
            rows = rows.push(
                container(item_row)
                    .padding([7, 10])
                    .width(Length::Fill)
                    .style(theme::list_row_container(true)),
            );
        }
    }

    container(
        column![
            row![
                text("传输队列")
                    .size(14.5)
                    .font(theme::FONT_SEMIBOLD)
                    .color(p.text_primary)
                    .wrapping(Wrapping::None),
                container(
                    text(state.transfers.len().to_string())
                        .size(11)
                        .font(theme::FONT_MONO_BOLD)
                        .wrapping(Wrapping::None),
                )
                .padding([1, 7])
                .style(theme::count_chip_container(!state.transfers.is_empty())),
                Space::new().width(Length::Fill),
                icons::icon(icons::SHIELD_CHECK, 13.5, p.text_muted),
                text("BLAKE3 校验 · 断点续传 · 支持文件夹递归")
                    .size(11.5)
                    .color(p.text_muted)
                    .wrapping(Wrapping::None),
            ]
            .spacing(7)
            .align_y(Alignment::Center),
            scrollable(rows)
                .direction(theme::slim_scrollbar())
                .style(theme::scrollable_style)
                .height(Length::Fixed(118.0)),
        ]
        .spacing(10),
    )
    .padding(14)
    .width(Length::Fill)
    .style(theme::card_container)
    .into()
}

fn table_header<'a>(
    all_selected: bool,
    on_toggle_all: Message,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    row![
        checkbox(all_selected)
            .size(15)
            .style(theme::checkbox_style)
            .on_toggle(move |_| on_toggle_all.clone()),
        text("名称")
            .size(11.5)
            .color(p.text_muted)
            .wrapping(Wrapping::None)
            .width(Length::Fill),
        text("大小")
            .size(11.5)
            .color(p.text_muted)
            .wrapping(Wrapping::None)
            .width(Length::Fixed(SIZE_COL_WIDTH))
            .align_x(Alignment::End),
        text("操作")
            .size(11.5)
            .color(p.text_muted)
            .wrapping(Wrapping::None)
            .width(Length::Fixed(ACTION_COL_WIDTH))
            .align_x(Alignment::End),
    ]
    .spacing(8)
    .padding([0, 10])
    .align_y(Alignment::Center)
    .into()
}

fn best_matching_root<'a>(
    current_path: &str,
    roots: &'a [entangle_proto::FileEntry],
) -> Option<&'a str> {
    roots
        .iter()
        .filter(|r| !r.path.is_empty() && current_path.starts_with(&r.path))
        .max_by_key(|r| r.path.len())
        .map(|r| r.path.as_str())
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
