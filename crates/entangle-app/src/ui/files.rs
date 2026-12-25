use std::path::PathBuf;

use entangle_files::TransferStatus;
use entangle_proto::TransferDirection;
use iced::widget::{Column, Row, Space, button, column, container, progress_bar, row, scrollable, text};
use iced::{Alignment, Element, Length, window};

use crate::app::FilesWindowState;
use crate::message::Message;
use crate::ui::theme;

pub fn view_files<'a>(
    window_id: window::Id,
    state: &'a FilesWindowState,
) -> Element<'a, Message> {
    let local_pane = view_local_pane(window_id, state);
    let remote_pane = view_remote_pane(window_id, state);
    let queue_pane = view_transfer_queue(window_id, state);

    let layout = column![
        row![local_pane, remote_pane]
            .spacing(12)
            .height(Length::FillPortion(3)),
        queue_pane,
    ]
    .spacing(12)
    .padding(14)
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
    let mut roots_row = Row::new().spacing(6);
    for root in &state.local_roots {
        let path = PathBuf::from(&root.path);
        roots_row = roots_row.push(
            button(text(&root.name).size(11))
                .padding([4, 8])
                .style(theme::secondary_button)
                .on_press(Message::FilesLocalNavigate(window_id, path)),
        );
    }

    let mut list = Column::new().spacing(4);
    for entry in &state.local_entries {
        let entry_path = PathBuf::from(&entry.path);
        let action_btn = if entry.is_dir {
            button(text("打开").size(11))
                .padding([4, 10])
                .style(theme::secondary_button)
                .on_press(Message::FilesLocalNavigate(window_id, entry_path))
        } else {
            button(text("上传 →").size(11))
                .padding([4, 10])
                .style(theme::primary_button)
                .on_press(Message::FilesUpload {
                    window_id,
                    local_path: entry_path,
                })
        };

        let icon = if entry.is_dir { "[目录]" } else { "[文件]" };
        list = list.push(
            container(
                row![
                    text(icon).size(11).color(theme::TEXT_MUTED),
                    text(&entry.name).size(13).width(Length::Fill),
                    text(format_bytes(entry.size))
                        .size(11)
                        .color(theme::TEXT_MUTED),
                    action_btn,
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([6, 10])
            .width(Length::Fill)
            .style(theme::item_container),
        );
    }

    container(
        column![
            row![
                text("本地文件").size(15),
                Space::new().width(Length::Fill),
                button(text("上级").size(11))
                    .padding([4, 10])
                    .style(theme::secondary_button)
                    .on_press(Message::FilesLocalUp(window_id)),
                button(text("刷新").size(11))
                    .padding([4, 10])
                    .style(theme::secondary_button)
                    .on_press(Message::FilesLocalRefresh(window_id)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            roots_row,
            text(state.local_dir.to_string_lossy().into_owned())
                .size(12)
                .color(theme::TEXT_MUTED),
            scrollable(list).height(Length::Fill),
        ]
        .spacing(8),
    )
    .padding(12)
    .width(Length::FillPortion(1))
    .height(Length::Fill)
    .style(theme::card_container)
    .into()
}

fn view_remote_pane<'a>(
    window_id: window::Id,
    state: &'a FilesWindowState,
) -> Element<'a, Message> {
    let mut roots_row = Row::new().spacing(6);
    for root in &state.remote_roots {
        roots_row = roots_row.push(
            button(text(&root.name).size(11))
                .padding([4, 8])
                .style(theme::secondary_button)
                .on_press(Message::FilesRemoteNavigate(window_id, root.path.clone())),
        );
    }

    let mut list = Column::new().spacing(4);
    if let Some(err) = &state.remote_error {
        list = list.push(text(err).size(12).color(theme::ACCENT_RED));
    }
    for entry in &state.remote_entries {
        let action_btn = if entry.is_dir {
            button(text("打开").size(11))
                .padding([4, 10])
                .style(theme::secondary_button)
                .on_press(Message::FilesRemoteNavigate(window_id, entry.path.clone()))
        } else {
            button(text("← 下载").size(11))
                .padding([4, 10])
                .style(theme::primary_button)
                .on_press(Message::FilesDownload {
                    window_id,
                    remote_entry: entry.clone(),
                })
        };

        let icon = if entry.is_dir { "[目录]" } else { "[文件]" };
        list = list.push(
            container(
                row![
                    text(icon).size(11).color(theme::TEXT_MUTED),
                    text(&entry.name).size(13).width(Length::Fill),
                    text(format_bytes(entry.size))
                        .size(11)
                        .color(theme::TEXT_MUTED),
                    action_btn,
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([6, 10])
            .width(Length::Fill)
            .style(theme::item_container),
        );
    }

    container(
        column![
            row![
                text(format!("远端文件 ({})", state.handle.host_name)).size(15),
                Space::new().width(Length::Fill),
                button(text("上级").size(11))
                    .padding([4, 10])
                    .style(theme::secondary_button)
                    .on_press(Message::FilesRemoteUp(window_id)),
                button(text("刷新").size(11))
                    .padding([4, 10])
                    .style(theme::secondary_button)
                    .on_press(Message::FilesRemoteRefresh(window_id)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            roots_row,
            text(if state.remote_dir.is_empty() {
                "正在读取远端目录..."
            } else {
                state.remote_dir.as_str()
            })
            .size(12)
            .color(theme::TEXT_MUTED),
            scrollable(list).height(Length::Fill),
        ]
        .spacing(8),
    )
    .padding(12)
    .width(Length::FillPortion(1))
    .height(Length::Fill)
    .style(theme::card_container)
    .into()
}

fn view_transfer_queue<'a>(
    window_id: window::Id,
    state: &'a FilesWindowState,
) -> Element<'a, Message> {
    let mut rows = Column::new().spacing(6);
    if state.transfers.is_empty() {
        rows = rows.push(
            text("暂无文件传输任务。点击文件旁的「上传 →」或「← 下载」，支持断点续传与 BLAKE3 校验。")
                .size(12)
                .color(theme::TEXT_MUTED),
        );
    } else {
        for task in &state.transfers {
            let dir = match task.direction {
                TransferDirection::Upload => "上传",
                TransferDirection::Download => "下载",
            };
            let pct = if task.total_bytes > 0 {
                (task.bytes_done as f32 / task.total_bytes as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let status_str = match &task.status {
                TransferStatus::Running => format!(
                    "{:.1}% · {}/s",
                    pct * 100.0,
                    format_bytes(task.speed_bytes_per_sec)
                ),
                TransferStatus::Completed => "已完成 (BLAKE3 校验通过)".into(),
                TransferStatus::Cancelled => "已取消（保留 .part 断点）".into(),
                TransferStatus::Failed(e) => format!("失败: {e}"),
            };

            let mut item_row = row![
                text(format!("[{dir}] {}", task.file_name))
                    .size(12)
                    .width(Length::FillPortion(2)),
                progress_bar(0.0..=1.0, pct).length(Length::FillPortion(2)),
                text(status_str).size(11).color(theme::TEXT_MUTED),
            ]
            .spacing(10)
            .align_y(Alignment::Center);

            if task.status == TransferStatus::Running {
                item_row = item_row.push(
                    button(text("取消").size(11))
                        .padding([3, 8])
                        .style(theme::danger_button)
                        .on_press(Message::FilesCancelTransfer(window_id, task.transfer_id)),
                );
            }
            rows = rows.push(item_row);
        }
    }

    container(
        column![
            text("传输队列").size(14),
            scrollable(rows).height(Length::Fixed(110.0)),
        ]
        .spacing(8),
    )
    .padding(12)
    .width(Length::Fill)
    .style(theme::card_container)
    .into()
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
