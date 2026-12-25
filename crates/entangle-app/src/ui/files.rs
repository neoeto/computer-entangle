use std::path::PathBuf;

use entangle_files::TransferStatus;
use entangle_proto::TransferDirection;
use iced::widget::{
    Column, Row, Space, button, column, container, progress_bar, row, rule, scrollable, text,
};
use iced::{Alignment, Color, Element, Length, window};

use crate::app::FilesWindowState;
use crate::message::Message;
use crate::ui::{icons, theme};

pub fn view_files<'a>(
    window_id: window::Id,
    state: &'a FilesWindowState,
) -> Element<'a, Message> {
    let local_pane = view_local_pane(window_id, state);
    let remote_pane = view_remote_pane(window_id, state);
    let queue_pane = view_transfer_queue(window_id, state);

    let layout = column![
        row![local_pane, remote_pane]
            .spacing(14)
            .height(Length::FillPortion(3)),
        queue_pane,
    ]
    .spacing(14)
    .padding(16)
    .height(Length::Fill);

    container(layout)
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

    let mut list = Column::new().spacing(2);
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
            let (entry_icon, size_str, action_btn) = if entry.is_dir {
                (
                    icons::icon(icons::FOLDER, 16.0, theme::ACCENT_AMBER),
                    "-".to_string(),
                    button(text("打开").size(11.5).font(theme::FONT_MEDIUM))
                        .padding([4, 12])
                        .style(theme::ghost_button)
                        .on_press(Message::FilesLocalNavigate(window_id, entry_path)),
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
                    }),
                )
            };

            list = list.push(
                container(
                    row![
                        entry_icon,
                        text(&entry.name)
                            .size(13)
                            .color(theme::TEXT_PRIMARY)
                            .width(Length::Fill),
                        text(size_str)
                            .size(11.5)
                            .font(theme::FONT_MONO)
                            .color(theme::TEXT_SECONDARY)
                            .width(Length::Fixed(78.0))
                            .align_x(Alignment::End),
                        container(action_btn)
                            .width(Length::Fixed(76.0))
                            .align_x(Alignment::End),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                )
                .padding([7, 10])
                .width(Length::Fill)
                .style(theme::list_row_container(idx % 2 == 1)),
            );
        }
    }

    container(
        column![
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
            table_header(),
            rule::horizontal(1).style(theme::rule_style),
            scrollable(list)
                .direction(theme::slim_scrollbar())
                .style(theme::scrollable_style)
                .height(Length::Fill),
        ]
        .spacing(9),
    )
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

    let mut list = Column::new().spacing(2);
    if let Some(err) = &state.remote_error {
        list = list.push(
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
            .style(theme::alert_card_container(theme::ACCENT_RED)),
        );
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
        let (entry_icon, size_str, action_btn) = if entry.is_dir {
            (
                icons::icon(icons::FOLDER, 16.0, theme::ACCENT_AMBER),
                "—".to_string(),
                button(text("打开").size(11.5).font(theme::FONT_MEDIUM))
                    .padding([4, 12])
                    .style(theme::ghost_button)
                    .on_press(Message::FilesRemoteNavigate(window_id, entry.path.clone())),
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
                }),
            )
        };

        list = list.push(
            container(
                row![
                    entry_icon,
                    text(&entry.name)
                        .size(13)
                        .color(theme::TEXT_PRIMARY)
                        .width(Length::Fill),
                    text(size_str)
                        .size(11.5)
                        .font(theme::FONT_MONO)
                        .color(theme::TEXT_SECONDARY)
                        .width(Length::Fixed(78.0))
                        .align_x(Alignment::End),
                    container(action_btn)
                        .width(Length::Fixed(76.0))
                        .align_x(Alignment::End),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .padding([7, 10])
            .width(Length::Fill)
            .style(theme::list_row_container(idx % 2 == 1)),
        );
    }

    container(
        column![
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
            table_header(),
            rule::horizontal(1).style(theme::rule_style),
            scrollable(list)
                .direction(theme::slim_scrollbar())
                .style(theme::scrollable_style)
                .height(Length::Fill),
        ]
        .spacing(9),
    )
    .padding(14)
    .width(Length::FillPortion(1))
    .height(Length::Fill)
    .style(theme::card_container)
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
                text("暂无文件传输任务。点击文件旁的「上传」或「下载」，支持 256 KiB 分块断点续传与 BLAKE3 完整性校验。")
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
                text("BLAKE3 校验 · 断点续传")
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

fn table_header<'a>() -> Element<'a, Message> {
    row![
        text("名称")
            .size(11.5)
            .color(theme::TEXT_MUTED)
            .width(Length::Fill),
        text("大小")
            .size(11.5)
            .color(theme::TEXT_MUTED)
            .width(Length::Fixed(78.0))
            .align_x(Alignment::End),
        text("操作")
            .size(11.5)
            .color(theme::TEXT_MUTED)
            .width(Length::Fixed(76.0))
            .align_x(Alignment::End),
    ]
    .spacing(10)
    .padding([0, 10])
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
