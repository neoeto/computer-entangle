use std::path::PathBuf;

use entangle_files::TransferStatus;
use entangle_proto::TransferDirection;
use iced::widget::{
    Column, Row, Space, button, checkbox, column, container, progress_bar, row, rule, scrollable,
    text, text_input,
};
use iced::{Alignment, Color, Element, Length, window};

use crate::app::{FileActionDialog, FilesWindowState};
use crate::message::Message;
use crate::ui::{icons, theme};

pub fn view_files<'a>(
    window_id: window::Id,
    state: &'a FilesWindowState,
) -> Element<'a, Message> {
    let shortcut_hint = if cfg!(target_os = "macos") {
        "Esc / ⌘W 关闭"
    } else {
        "Esc / Ctrl+W 关闭"
    };

    let header_bar = container(
        row![
            icons::icon(icons::FOLDER, 16.0, theme::ACCENT_SKY),
            text("文件传输")
                .size(14)
                .font(theme::FONT_SEMIBOLD)
                .color(theme::TEXT_PRIMARY),
            container(
                text(format!(
                    "{} ({})",
                    state.handle.host_name, state.handle.host_device_id
                ))
                .size(11.5)
                .font(theme::FONT_MONO)
                .color(theme::TEXT_SECONDARY)
            )
            .padding([3, 9])
            .style(theme::neutral_pill_container),
            Space::new().width(Length::Fill),
            text(shortcut_hint)
                .size(11)
                .color(theme::TEXT_MUTED),
            button(
                row![
                    icons::icon(icons::CLOSE, 13.0, Color::from_rgb(0.99, 0.58, 0.58)),
                    text("关闭").size(12).font(theme::FONT_SEMIBOLD),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([5, 12])
            .style(theme::danger_ghost_button)
            .on_press(Message::FilesClose(window_id)),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .padding([8, 16])
    .width(Length::Fill)
    .style(theme::toolbar_container);

    let local_pane = view_local_pane(window_id, state);
    let remote_pane = view_remote_pane(window_id, state);
    let queue_pane = view_transfer_queue(window_id, state);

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
) -> Element<'a, Message> {
    let current_path_str = state.local_dir.to_string_lossy().into_owned();
    let active_root = best_matching_root(&current_path_str, &state.local_roots);

    let mut roots_row = Row::new().spacing(6).align_y(Alignment::Center);
    for root in &state.local_roots {
        let path = PathBuf::from(&root.path);
        let is_active = active_root == Some(root.path.as_str());
        roots_row = roots_row.push(
            button(text(&root.name).size(11.5).font(if is_active {
                theme::FONT_SEMIBOLD
            } else {
                theme::FONT_MEDIUM
            }))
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
                icons::icon(icons::FOLDER_PLUS, 12.5, theme::TEXT_SECONDARY),
                text("新建").size(11.5),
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
                    icons::icon(icons::EDIT, 12.0, theme::TEXT_SECONDARY),
                    text("重命名").size(11.5),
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
                    icons::icon(icons::TRASH, 12.0, theme::ACCENT_RED),
                    text(format!("删除({sel_count})")).size(11.5),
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
                        .font(theme::FONT_MEDIUM),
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
        list = list.push(error_alert(err));
    }
    if state.local_entries.is_empty() {
        list = list.push(
            container(text("此目录为空").size(12.5).color(theme::TEXT_MUTED))
                .width(Length::Fill)
                .padding([32, 0])
                .center_x(Length::Fill),
        );
    } else {
        for (idx, entry) in state.local_entries.iter().enumerate() {
            let entry_path = PathBuf::from(&entry.path);
            let is_checked = state.selected_local.contains(&entry_path);
            let toggle_path = entry_path.clone();

            let (entry_icon, size_str, action_btns): (Element<'_, Message>, String, Element<'_, Message>) =
                if entry.is_dir {
                    (
                        icons::icon(icons::FOLDER, 16.0, theme::ACCENT_AMBER),
                        "目录".to_string(),
                        row![
                            button(text("打开").size(11).font(theme::FONT_MEDIUM))
                                .padding([4, 8])
                                .style(theme::ghost_button)
                                .on_press(Message::FilesLocalNavigate(
                                    window_id,
                                    entry_path.clone()
                                )),
                            button(
                                row![
                                    icons::icon(icons::UPLOAD, 11.5, Color::WHITE),
                                    text("传").size(11).font(theme::FONT_MEDIUM),
                                ]
                                .spacing(3)
                                .align_y(Alignment::Center),
                            )
                            .padding([4, 8])
                            .style(theme::primary_button)
                            .on_press(Message::FilesUpload {
                                window_id,
                                local_path: entry_path,
                            }),
                        ]
                        .spacing(4)
                        .align_y(Alignment::Center)
                        .into(),
                    )
                } else {
                    (
                        icons::icon(icons::FILE, 15.5, theme::ACCENT_SKY),
                        format_bytes(entry.size),
                        button(
                            row![
                                text("上传").size(11.5).font(theme::FONT_MEDIUM),
                                icons::icon(icons::UPLOAD, 12.0, Color::WHITE),
                            ]
                            .spacing(4)
                            .align_y(Alignment::Center),
                        )
                        .padding([4, 10])
                        .style(theme::primary_button)
                        .on_press(Message::FilesUpload {
                            window_id,
                            local_path: entry_path,
                        })
                        .into(),
                    )
                };

            list = list.push(
                container(
                    row![
                        checkbox(is_checked)
                            .size(15)
                            .style(theme::checkbox_style)
                            .on_toggle(move |_| {
                                Message::FilesToggleSelectLocal(window_id, toggle_path.clone())
                            }),
                        entry_icon,
                        text(&entry.name)
                            .size(13)
                            .color(theme::TEXT_PRIMARY)
                            .width(Length::Fill),
                        text(size_str)
                            .size(11.5)
                            .font(theme::FONT_MONO)
                            .color(theme::TEXT_SECONDARY)
                            .width(Length::Fixed(72.0))
                            .align_x(Alignment::End),
                        container(action_btns)
                            .width(Length::Fixed(98.0))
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

    let mut content = column![
        row![
            icons::icon(icons::HARD_DRIVE, 16.0, theme::ACCENT_SKY),
            text("本地文件")
                .size(15)
                .font(theme::FONT_SEMIBOLD)
                .color(theme::TEXT_PRIMARY),
            container(
                text(state.local_entries.len().to_string())
                    .size(11)
                    .font(theme::FONT_MONO_BOLD)
            )
            .padding([1, 7])
            .style(theme::count_chip_container(false)),
            Space::new().width(Length::Fill),
            button(
                row![
                    icons::icon(icons::ARROW_UP, 12.0, theme::TEXT_SECONDARY),
                    text("上级").size(11.5),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 10])
            .style(theme::secondary_button)
            .on_press(Message::FilesLocalUp(window_id)),
            button(
                row![
                    icons::icon(icons::REFRESH, 12.0, theme::TEXT_SECONDARY),
                    text("刷新").size(11.5),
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
        roots_row,
        container(
            text(current_path_str)
                .size(12)
                .color(theme::TEXT_SECONDARY)
        )
        .padding([7, 11])
        .width(Length::Fill)
        .style(theme::inset_well_container),
        action_bar,
    ]
    .spacing(8);

    if let Some(dialog) = &state.dialog
        && !dialog.is_remote()
    {
        content = content.push(view_inline_dialog(window_id, dialog));
    }

    content = content
        .push(table_header(
            all_selected,
            Message::FilesToggleSelectAllLocal(window_id),
        ))
        .push(rule::horizontal(1).style(theme::rule_style))
        .push(
            scrollable(list)
                .direction(theme::slim_scrollbar())
                .style(theme::scrollable_style)
                .height(Length::Fill),
        );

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
) -> Element<'a, Message> {
    let active_root = best_matching_root(&state.remote_dir, &state.remote_roots);

    let mut roots_row = Row::new().spacing(6).align_y(Alignment::Center);
    for root in &state.remote_roots {
        let is_active = active_root == Some(root.path.as_str());
        roots_row = roots_row.push(
            button(text(&root.name).size(11.5).font(if is_active {
                theme::FONT_SEMIBOLD
            } else {
                theme::FONT_MEDIUM
            }))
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
                icons::icon(icons::FOLDER_PLUS, 12.5, theme::TEXT_SECONDARY),
                text("新建").size(11.5),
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
                    icons::icon(icons::EDIT, 12.0, theme::TEXT_SECONDARY),
                    text("重命名").size(11.5),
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
                    icons::icon(icons::TRASH, 12.0, theme::ACCENT_RED),
                    text(format!("删除({sel_count})")).size(11.5),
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
                        .font(theme::FONT_MEDIUM),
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
        list = list.push(error_alert(err));
    } else if state.remote_entries.is_empty() {
        let empty_msg = if state.remote_dir.is_empty() {
            "正在读取远端目录..."
        } else {
            "此目录为空"
        };
        list = list.push(
            container(text(empty_msg).size(12.5).color(theme::TEXT_MUTED))
                .width(Length::Fill)
                .padding([32, 0])
                .center_x(Length::Fill),
        );
    }

    for (idx, entry) in state.remote_entries.iter().enumerate() {
        let is_checked = state.selected_remote.contains(&entry.path);
        let toggle_path = entry.path.clone();

        let (entry_icon, size_str, action_btns): (Element<'_, Message>, String, Element<'_, Message>) =
            if entry.is_dir {
                (
                    icons::icon(icons::FOLDER, 16.0, theme::ACCENT_AMBER),
                    "目录".to_string(),
                    row![
                        button(text("打开").size(11).font(theme::FONT_MEDIUM))
                            .padding([4, 8])
                            .style(theme::ghost_button)
                            .on_press(Message::FilesRemoteNavigate(window_id, entry.path.clone())),
                        button(
                            row![
                                icons::icon(icons::DOWNLOAD, 11.5, Color::WHITE),
                                text("下").size(11).font(theme::FONT_MEDIUM),
                            ]
                            .spacing(3)
                            .align_y(Alignment::Center),
                        )
                        .padding([4, 8])
                        .style(theme::primary_button)
                        .on_press(Message::FilesDownload {
                            window_id,
                            remote_entry: entry.clone(),
                        }),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center)
                    .into(),
                )
            } else {
                (
                    icons::icon(icons::FILE, 15.5, theme::ACCENT_SKY),
                    format_bytes(entry.size),
                    button(
                        row![
                            text("下载").size(11.5).font(theme::FONT_MEDIUM),
                            icons::icon(icons::DOWNLOAD, 12.0, Color::WHITE),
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

        list = list.push(
            container(
                row![
                    checkbox(is_checked)
                        .size(15)
                        .style(theme::checkbox_style)
                        .on_toggle(move |_| {
                            Message::FilesToggleSelectRemote(window_id, toggle_path.clone())
                        }),
                    entry_icon,
                    text(&entry.name)
                        .size(13)
                        .color(theme::TEXT_PRIMARY)
                        .width(Length::Fill),
                    text(size_str)
                        .size(11.5)
                        .font(theme::FONT_MONO)
                        .color(theme::TEXT_SECONDARY)
                        .width(Length::Fixed(72.0))
                        .align_x(Alignment::End),
                    container(action_btns)
                        .width(Length::Fixed(98.0))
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

    let mut content = column![
        row![
            icons::icon(icons::GLOBE, 16.0, theme::ACCENT_CYAN),
            text(format!("远端文件 ({})", state.handle.host_name))
                .size(15)
                .font(theme::FONT_SEMIBOLD)
                .color(theme::TEXT_PRIMARY),
            container(
                text(state.remote_entries.len().to_string())
                    .size(11)
                    .font(theme::FONT_MONO_BOLD)
            )
            .padding([1, 7])
            .style(theme::count_chip_container(false)),
            Space::new().width(Length::Fill),
            button(
                row![
                    icons::icon(icons::ARROW_UP, 12.0, theme::TEXT_SECONDARY),
                    text("上级").size(11.5),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 10])
            .style(theme::secondary_button)
            .on_press(Message::FilesRemoteUp(window_id)),
            button(
                row![
                    icons::icon(icons::REFRESH, 12.0, theme::TEXT_SECONDARY),
                    text("刷新").size(11.5),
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
        roots_row,
        container(
            text(if state.remote_dir.is_empty() {
                "正在读取远端目录..."
            } else {
                state.remote_dir.as_str()
            })
            .size(12)
            .color(theme::TEXT_SECONDARY)
        )
        .padding([7, 11])
        .width(Length::Fill)
        .style(theme::inset_well_container),
        action_bar,
    ]
    .spacing(8);

    if let Some(dialog) = &state.dialog
        && dialog.is_remote()
    {
        content = content.push(view_inline_dialog(window_id, dialog));
    }

    content = content
        .push(table_header(
            all_selected,
            Message::FilesToggleSelectAllRemote(window_id),
        ))
        .push(rule::horizontal(1).style(theme::rule_style))
        .push(
            scrollable(list)
                .direction(theme::slim_scrollbar())
                .style(theme::scrollable_style)
                .height(Length::Fill),
        );

    container(content)
        .padding(14)
        .width(Length::FillPortion(1))
        .height(Length::Fill)
        .style(theme::card_container)
        .into()
}

fn view_inline_dialog<'a>(
    window_id: window::Id,
    dialog: &'a FileActionDialog,
) -> Element<'a, Message> {
    match dialog {
        FileActionDialog::CreateDir { name, .. } => container(
            row![
                icons::icon(icons::FOLDER_PLUS, 14.0, theme::ACCENT_SKY),
                text_input("输入新文件夹名称...", name)
                    .on_input(move |v| Message::FilesDialogInputChanged(window_id, v))
                    .on_submit(Message::FilesDialogConfirm(window_id))
                    .size(12.5)
                    .padding([5, 9])
                    .style(theme::text_input_style)
                    .width(Length::Fill),
                button(text("创建").size(11.5).font(theme::FONT_MEDIUM))
                    .padding([5, 11])
                    .style(theme::primary_button)
                    .on_press(Message::FilesDialogConfirm(window_id)),
                button(text("取消").size(11.5))
                    .padding([5, 9])
                    .style(theme::secondary_button)
                    .on_press(Message::FilesDialogCancel(window_id)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([7, 10])
        .width(Length::Fill)
        .style(theme::alert_card_container(theme::ACCENT_BLUE))
        .into(),
        FileActionDialog::Rename { new_name, .. } => container(
            row![
                icons::icon(icons::EDIT, 14.0, theme::ACCENT_SKY),
                text_input("输入新名称...", new_name)
                    .on_input(move |v| Message::FilesDialogInputChanged(window_id, v))
                    .on_submit(Message::FilesDialogConfirm(window_id))
                    .size(12.5)
                    .padding([5, 9])
                    .style(theme::text_input_style)
                    .width(Length::Fill),
                button(text("重命名").size(11.5).font(theme::FONT_MEDIUM))
                    .padding([5, 11])
                    .style(theme::primary_button)
                    .on_press(Message::FilesDialogConfirm(window_id)),
                button(text("取消").size(11.5))
                    .padding([5, 9])
                    .style(theme::secondary_button)
                    .on_press(Message::FilesDialogCancel(window_id)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([7, 10])
        .width(Length::Fill)
        .style(theme::alert_card_container(theme::ACCENT_BLUE))
        .into(),
        FileActionDialog::ConfirmDelete { targets, .. } => {
            let summary = if targets.len() == 1 {
                format!("确认永久删除「{}」？", targets[0].1)
            } else {
                format!("确认永久删除已选中的 {} 个项目？", targets.len())
            };
            container(
                row![
                    icons::icon(icons::ALERT_TRIANGLE, 14.0, theme::ACCENT_RED),
                    text(summary)
                        .size(12)
                        .color(Color::from_rgb(0.99, 0.78, 0.78))
                        .width(Length::Fill),
                    button(text("确认删除").size(11.5).font(theme::FONT_SEMIBOLD))
                        .padding([5, 11])
                        .style(theme::danger_button)
                        .on_press(Message::FilesDialogConfirm(window_id)),
                    button(text("取消").size(11.5))
                        .padding([5, 9])
                        .style(theme::secondary_button)
                        .on_press(Message::FilesDialogCancel(window_id)),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([7, 10])
            .width(Length::Fill)
            .style(theme::alert_card_container(theme::ACCENT_RED))
            .into()
        }
    }
}

fn error_alert<'a>(err: &'a str) -> Element<'a, Message> {
    container(
        row![
            icons::icon(icons::ALERT_TRIANGLE, 14.0, theme::ACCENT_RED),
            text(err).size(12).color(Color::from_rgb(0.99, 0.72, 0.72)),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .padding([8, 10])
    .width(Length::Fill)
    .style(theme::alert_card_container(theme::ACCENT_RED))
    .into()
}

fn view_transfer_queue<'a>(
    window_id: window::Id,
    state: &'a FilesWindowState,
) -> Element<'a, Message> {
    let mut rows = Column::new().spacing(8);
    if state.transfers.is_empty() {
        rows = rows.push(
            container(
                text("暂无文件传输任务。支持勾选批量传输、文件夹递归上传/下载，以及拖拽文件或目录直接上传。")
                    .size(12.5)
                    .color(theme::TEXT_MUTED),
            )
            .width(Length::Fill)
            .padding([24, 8])
            .center_x(Length::Fill),
        );
    } else {
        for task in &state.transfers {
            let (dir_label, dir_color) = match task.direction {
                TransferDirection::Upload => ("上传", theme::ACCENT_CYAN),
                TransferDirection::Download => ("下载", theme::ACCENT_GREEN),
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
                    theme::TEXT_SECONDARY,
                    dir_color,
                ),
                TransferStatus::Completed => (
                    "已完成 · BLAKE3 校验通过".into(),
                    theme::ACCENT_GREEN,
                    theme::ACCENT_GREEN,
                ),
                TransferStatus::Cancelled => (
                    "已取消 · 保留 .part 断点".into(),
                    theme::ACCENT_AMBER,
                    theme::ACCENT_AMBER,
                ),
                TransferStatus::Failed(e) => {
                    (format!("失败: {e}"), theme::ACCENT_RED, theme::ACCENT_RED)
                }
            };

            let status_el = if matches!(task.status, TransferStatus::Running) {
                text(status_str)
                    .size(11.5)
                    .font(theme::FONT_MONO)
                    .color(status_color)
                    .width(Length::Fixed(185.0))
                    .align_x(Alignment::End)
            } else {
                text(status_str)
                    .size(11.5)
                    .color(status_color)
                    .width(Length::Fixed(185.0))
                    .align_x(Alignment::End)
            };

            let mut item_row = row![
                container(text(dir_label).size(11).font(theme::FONT_SEMIBOLD))
                    .padding([2, 8])
                    .style(theme::badge_container(dir_color)),
                text(&task.file_name)
                    .size(12.5)
                    .font(theme::FONT_MEDIUM)
                    .color(theme::TEXT_PRIMARY)
                    .width(Length::FillPortion(2)),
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
                    button(text("取消").size(11).font(theme::FONT_MEDIUM))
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
                    .color(theme::TEXT_PRIMARY),
                container(
                    text(state.transfers.len().to_string())
                        .size(11)
                        .font(theme::FONT_MONO_BOLD)
                )
                .padding([1, 7])
                .style(theme::count_chip_container(!state.transfers.is_empty())),
                Space::new().width(Length::Fill),
                icons::icon(icons::SHIELD_CHECK, 13.5, theme::TEXT_MUTED),
                text("BLAKE3 校验 · 断点续传 · 支持文件夹递归")
                    .size(11.5)
                    .color(theme::TEXT_MUTED),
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

fn table_header<'a>(all_selected: bool, on_toggle_all: Message) -> Element<'a, Message> {
    row![
        checkbox(all_selected)
            .size(15)
            .style(theme::checkbox_style)
            .on_toggle(move |_| on_toggle_all.clone()),
        text("名称")
            .size(11.5)
            .color(theme::TEXT_MUTED)
            .width(Length::Fill),
        text("大小")
            .size(11.5)
            .color(theme::TEXT_MUTED)
            .width(Length::Fixed(72.0))
            .align_x(Alignment::End),
        text("操作")
            .size(11.5)
            .color(theme::TEXT_MUTED)
            .width(Length::Fixed(98.0))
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
