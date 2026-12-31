//! Lightweight VT100 / xterm-256color remote terminal UI (standalone window & in-session drawer).

use std::sync::Arc;

use entangle_core::{ClientSessionHandle, TerminalEvent, TerminalStreamHandle};
use iced::advanced::input_method::{self, InputMethod, Purpose};
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::text::{self as adv_text, Paragraph as _, Renderer as _};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Renderer as _, Shell};
use iced::font::{Style as FontStyle, Weight};
use iced::widget::text::{LineHeight, Shaping, Wrapping};
use iced::widget::{Row, Space, button, column, container, row, rule, scrollable, text};
use iced::{
    Alignment, Background, Border, Color, Element, Event, Font, Length, Pixels, Point, Rectangle,
    Shadow, Size, Theme, alignment, mouse, window,
};
use parking_lot::Mutex;
use tokio::sync::{mpsc, watch};

use crate::message::Message;
use crate::ui::icons;
use crate::ui::theme::{self, UiPalette};

const DEFAULT_COLS: u16 = 100;
const DEFAULT_ROWS: u16 = 28;
const SCROLLBACK_LIMIT: usize = 2_000;
const CANVAS_PAD_X: f32 = 10.0;
const CANVAS_PAD_Y: f32 = 8.0;

// Midnight terminal surface palette (readable in both Dark & Light app themes)
const TERM_BG: Color = Color::from_rgb(0.039, 0.059, 0.110); // #0A0F1C
const TERM_FG: Color = Color::from_rgb(0.886, 0.910, 0.941); // #E2E8F0
const TERM_SELECTION_BG: Color = Color::from_rgba(0.220, 0.741, 0.973, 0.30);
const TERM_CURSOR_BG: Color = Color::from_rgb(0.220, 0.741, 0.973); // #38BDF8
const TERM_CURSOR_FG: Color = Color::from_rgb(0.031, 0.051, 0.098);

/// Identifies which container owns a terminal panel (dedicated window or in-session drawer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalTarget {
    Window(window::Id),
    SessionDrawer(window::Id),
}

impl TerminalTarget {
    pub fn window_id(self) -> window::Id {
        match self {
            Self::Window(id) | Self::SessionDrawer(id) => id,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalCellPos {
    pub row: usize,
    pub col: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSelection {
    pub start: TerminalCellPos,
    pub end: TerminalCellPos,
}

impl TerminalSelection {
    pub fn ordered(self) -> (TerminalCellPos, TerminalCellPos) {
        if (self.start.row, self.start.col) <= (self.end.row, self.end.col) {
            (self.start, self.end)
        } else {
            (self.end, self.start)
        }
    }

    pub fn contains(self, row: usize, col: usize) -> bool {
        let (a, b) = self.ordered();
        (row, col) >= (a.row, a.col) && (row, col) <= (b.row, b.col)
    }

    pub fn is_single_cell(self) -> bool {
        self.start == self.end
    }
}

#[derive(Debug, Clone)]
pub enum TerminalLifecycleEvent {
    Ready { shell_name: String, cwd: String },
    Exited(Option<i32>),
    Error(String),
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalTabStatus {
    Connecting,
    Running { shell_name: String, cwd: String },
    Exited(Option<i32>),
    Error(String),
}

pub struct TerminalTabState {
    pub tab_id: u64,
    pub title: String,
    pub requested_cwd: Option<String>,
    pub status: TerminalTabStatus,
    pub stream: Option<TerminalStreamHandle>,
    pub parser: Arc<Mutex<vt100::Parser>>,
    pub version_tx: watch::Sender<u64>,
    pub version_rx: watch::Receiver<u64>,
    pub cols: u16,
    pub rows: u16,
    opened_dims: (u16, u16),
    pub scrollback_offset: usize,
    pub selection: Option<TerminalSelection>,
    pub selecting: bool,
    pub ime_preedit: String,
}

impl TerminalTabState {
    pub fn new(tab_id: u64, cols: u16, rows: u16, requested_cwd: Option<String>) -> Self {
        let cols = cols.clamp(20, 500);
        let rows = rows.clamp(6, 200);
        let (version_tx, version_rx) = watch::channel(0u64);
        Self {
            tab_id,
            title: format!("终端 #{tab_id}"),
            requested_cwd,
            status: TerminalTabStatus::Connecting,
            stream: None,
            parser: Arc::new(Mutex::new(vt100::Parser::new(rows, cols, SCROLLBACK_LIMIT))),
            version_tx,
            version_rx,
            cols,
            rows,
            opened_dims: (cols, rows),
            scrollback_offset: 0,
            selection: None,
            selecting: false,
            ime_preedit: String::new(),
        }
    }

    pub fn attach_stream(
        &mut self,
        stream: TerminalStreamHandle,
        mut ev_rx: mpsc::UnboundedReceiver<TerminalEvent>,
        lifecycle_tx: mpsc::UnboundedSender<(u64, TerminalLifecycleEvent)>,
    ) {
        // Sync any resize that occurred while the stream was still opening.
        if (self.cols, self.rows) != self.opened_dims {
            stream.resize(self.cols, self.rows);
            self.opened_dims = (self.cols, self.rows);
        }
        let reply_stream = stream.clone();
        self.stream = Some(stream);
        let tab_id = self.tab_id;
        let parser = self.parser.clone();
        let version_tx = self.version_tx.clone();
        tokio::spawn(async move {
            let mut seq = 1u64;
            let mut query_scanner = TerminalQueryScanner::default();
            while let Some(ev) = ev_rx.recv().await {
                match ev {
                    TerminalEvent::Output(bytes) => {
                        let replies = {
                            let mut guard = parser.lock();
                            query_scanner.process_with_replies(&mut guard, &bytes)
                        };
                        for reply in replies {
                            reply_stream.send_input(reply);
                        }
                        let _ = version_tx.send(seq);
                        seq = seq.wrapping_add(1);
                    }
                    TerminalEvent::Ready { shell_name, cwd } => {
                        let _ = lifecycle_tx
                            .send((tab_id, TerminalLifecycleEvent::Ready { shell_name, cwd }));
                        let _ = version_tx.send(seq);
                        seq = seq.wrapping_add(1);
                    }
                    TerminalEvent::Exited { exit_code } => {
                        let _ =
                            lifecycle_tx.send((tab_id, TerminalLifecycleEvent::Exited(exit_code)));
                        let _ = version_tx.send(seq);
                        seq = seq.wrapping_add(1);
                    }
                    TerminalEvent::Error(reason) => {
                        let _ = lifecycle_tx.send((tab_id, TerminalLifecycleEvent::Error(reason)));
                        let _ = version_tx.send(seq);
                        seq = seq.wrapping_add(1);
                    }
                    TerminalEvent::Closed => {
                        let _ = lifecycle_tx.send((tab_id, TerminalLifecycleEvent::Closed));
                        let _ = version_tx.send(seq);
                        break;
                    }
                }
            }
        });
    }

    pub fn apply_lifecycle(&mut self, ev: TerminalLifecycleEvent) {
        match ev {
            TerminalLifecycleEvent::Ready { shell_name, cwd } => {
                self.title = shell_name.clone();
                self.status = TerminalTabStatus::Running { shell_name, cwd };
            }
            TerminalLifecycleEvent::Exited(code) => {
                self.status = TerminalTabStatus::Exited(code);
                self.stream = None;
            }
            TerminalLifecycleEvent::Error(reason) => {
                self.status = TerminalTabStatus::Error(reason);
                self.stream = None;
            }
            TerminalLifecycleEvent::Closed => {
                if matches!(
                    self.status,
                    TerminalTabStatus::Connecting | TerminalTabStatus::Running { .. }
                ) {
                    self.status = TerminalTabStatus::Exited(None);
                }
                self.stream = None;
            }
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let cols = cols.clamp(20, 500);
        let rows = rows.clamp(6, 200);
        if self.cols == cols && self.rows == rows {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        {
            let mut guard = self.parser.lock();
            guard.set_size(rows, cols);
        }
        if let Some(stream) = &self.stream {
            stream.resize(cols, rows);
            self.opened_dims = (cols, rows);
        }
    }

    pub fn send_bytes(&mut self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        if self.scrollback_offset > 0 {
            self.set_scrollback(0);
        }
        self.selection = None;
        if let Some(stream) = &self.stream {
            stream.send_input(bytes);
        }
    }

    pub fn send_paste(&mut self, raw: &str) {
        if raw.is_empty() {
            return;
        }
        let normalized = raw.replace("\r\n", "\r").replace('\n', "\r");
        let bracketed = self.parser.lock().screen().bracketed_paste();
        let bytes = if bracketed {
            format!("\x1b[200~{normalized}\x1b[201~").into_bytes()
        } else {
            normalized.into_bytes()
        };
        self.send_bytes(bytes);
    }

    pub fn set_scrollback(&mut self, offset: usize) {
        let mut guard = self.parser.lock();
        guard.set_scrollback(offset);
        self.scrollback_offset = guard.screen().scrollback();
    }

    pub fn scroll_by(&mut self, delta_lines: isize) {
        let desired = if delta_lines >= 0 {
            self.scrollback_offset.saturating_add(delta_lines as usize)
        } else {
            self.scrollback_offset
                .saturating_sub(delta_lines.unsigned_abs())
        };
        self.set_scrollback(desired);
    }

    pub fn app_cursor_mode(&self) -> bool {
        self.parser.lock().screen().application_cursor()
    }

    pub fn selected_text(&self) -> Option<String> {
        let sel = self.selection?;
        if sel.is_single_cell() {
            return None;
        }
        let mut guard = self.parser.lock();
        guard.set_scrollback(self.scrollback_offset);
        let text = extract_selected_text(guard.screen(), sel);
        (!text.is_empty()).then_some(text)
    }

    pub fn reset_for_reconnect(&mut self) {
        self.close();
        self.status = TerminalTabStatus::Connecting;
        self.opened_dims = (self.cols, self.rows);
        self.selection = None;
        self.selecting = false;
        self.ime_preedit.clear();
        self.scrollback_offset = 0;
        *self.parser.lock() = vt100::Parser::new(self.rows, self.cols, SCROLLBACK_LIMIT);
    }

    pub fn close(&mut self) {
        if let Some(stream) = self.stream.take() {
            stream.close();
        }
    }
}

pub struct TerminalPanelState {
    pub tabs: Vec<TerminalTabState>,
    pub active_tab: usize,
    pub focused: bool,
    pub font_size: f32,
}

impl TerminalPanelState {
    pub fn new(initial_tab: TerminalTabState) -> Self {
        Self {
            tabs: vec![initial_tab],
            active_tab: 0,
            focused: true,
            font_size: 13.5,
        }
    }

    pub fn active(&self) -> Option<&TerminalTabState> {
        self.tabs.get(self.active_tab).or_else(|| self.tabs.first())
    }

    pub fn active_mut(&mut self) -> Option<&mut TerminalTabState> {
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
        self.tabs.get_mut(self.active_tab)
    }

    pub fn tab_by_id_mut(&mut self, tab_id: u64) -> Option<&mut TerminalTabState> {
        self.tabs.iter_mut().find(|t| t.tab_id == tab_id)
    }

    pub fn close_all(&mut self) {
        for tab in &mut self.tabs {
            tab.close();
        }
    }
}

pub struct TerminalWindowState {
    pub handle: ClientSessionHandle,
    pub panel: TerminalPanelState,
    pub disconnect_notice: Option<String>,
}

pub fn default_terminal_dims() -> (u16, u16) {
    (DEFAULT_COLS, DEFAULT_ROWS)
}

pub fn extract_selected_text(screen: &vt100::Screen, selection: TerminalSelection) -> String {
    let (start, end) = selection.ordered();
    let (rows, cols) = screen.size();
    let rows = rows as usize;
    let cols = cols as usize;
    if rows == 0 || cols == 0 {
        return String::new();
    }
    let start_row = start.row.min(rows - 1);
    let end_row = end.row.min(rows - 1);

    let mut lines = Vec::with_capacity(end_row - start_row + 1);
    for row in start_row..=end_row {
        let c_start = if row == start_row {
            start.col.min(cols - 1)
        } else {
            0
        };
        let c_end = if row == end_row {
            end.col.min(cols - 1)
        } else {
            cols - 1
        };
        let mut line = String::new();
        for col in c_start..=c_end {
            if let Some(cell) = screen.cell(row as u16, col as u16) {
                if cell.is_wide_continuation() {
                    continue;
                }
                let content = cell.contents();
                if content.is_empty() {
                    line.push(' ');
                } else {
                    line.push_str(&content);
                }
            }
        }
        lines.push(line.trim_end().to_string());
    }
    lines.join("\n")
}

// ============================================================================
// Standalone Terminal Window View
// ============================================================================

pub fn view_terminal_window<'a>(
    window_id: window::Id,
    state: &'a TerminalWindowState,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let target = TerminalTarget::Window(window_id);
    let telemetry = state.handle.telemetry();
    let route_short = match telemetry.route {
        Some(entangle_transport::TransportRouteKind::LanDirect) => "LAN",
        Some(entangle_transport::TransportRouteKind::WanP2pDirect) => "P2P",
        Some(entangle_transport::TransportRouteKind::WanRelayed) => "中继",
        None => "连接中",
    };

    let mode_badge = if state.handle.is_headless() {
        let label = if telemetry.rtt_ms > 0.0 {
            format!("免画面直连 · {route_short} · {:.1}ms", telemetry.rtt_ms)
        } else {
            format!("免画面直连 · {route_short}")
        };
        container(text(label).size(11).font(theme::FONT_MEDIUM))
            .padding([3, 9])
            .style(theme::badge_container(p.accent_cyan))
    } else {
        container(text("会话共享终端").size(11).font(theme::FONT_MEDIUM))
            .padding([3, 9])
            .style(theme::badge_container(p.accent_sky))
    };

    let close_label = if state.handle.is_headless() {
        "关闭"
    } else {
        "关闭窗口"
    };

    let header_bar = container(
        row![
            icons::icon(icons::TERMINAL, 16.0, p.accent_cyan),
            text("轻量远程终端")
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
            mode_badge,
            Space::new().width(Length::Fill),
            button(
                row![
                    icons::icon(icons::FOLDER, 13.0, p.accent_sky),
                    text("文件传输")
                        .size(12)
                        .font(theme::FONT_MEDIUM)
                        .wrapping(Wrapping::None),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([5, 11])
            .style(theme::secondary_button)
            .on_press(Message::TerminalOpenFileManager(window_id)),
            button(
                row![
                    icons::icon(icons::CLOSE, 13.0, p.text_danger_ghost),
                    text(close_label)
                        .size(12)
                        .font(theme::FONT_SEMIBOLD)
                        .wrapping(Wrapping::None),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([5, 12])
            .style(theme::danger_ghost_button)
            .on_press(Message::TerminalCloseWindow(window_id)),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .padding([8, 14])
    .width(Length::Fill)
    .style(theme::toolbar_container);

    let mut content = column![header_bar].height(Length::Fill);

    if let Some(notice) = &state.disconnect_notice {
        content = content.push(
            container(
                row![
                    icons::icon(icons::ALERT_TRIANGLE, 14.0, p.accent_amber),
                    text(notice).size(12).color(p.text_primary),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([8, 14])
            .width(Length::Fill)
            .style(theme::alert_card_container(p.accent_amber)),
        );
    }

    content = content.push(
        container(view_terminal_panel(target, &state.panel, false, p))
            .padding([8, 12])
            .width(Length::Fill)
            .height(Length::Fill),
    );

    container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::root_container)
        .into()
}

// ============================================================================
// In-Session Collapsible Bottom Drawer View
// ============================================================================

pub fn view_terminal_drawer<'a>(
    window_id: window::Id,
    panel: &'a TerminalPanelState,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let target = TerminalTarget::SessionDrawer(window_id);
    container(column![
        rule::horizontal(1).style(theme::rule_style),
        container(view_terminal_panel(target, panel, true, p))
            .padding([6, 10])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::toolbar_container),
    ])
    .width(Length::Fill)
    .height(Length::FillPortion(2))
    .into()
}

fn view_terminal_panel<'a>(
    target: TerminalTarget,
    panel: &'a TerminalPanelState,
    is_drawer: bool,
    p: &'static UiPalette,
) -> Element<'a, Message> {
    let mut tab_strip = Row::new().spacing(5).align_y(Alignment::Center);
    for (idx, tab) in panel.tabs.iter().enumerate() {
        let active = idx == panel.active_tab;
        let dot_color = match &tab.status {
            TerminalTabStatus::Running { .. } => p.accent_green,
            TerminalTabStatus::Connecting => p.accent_amber,
            TerminalTabStatus::Exited(_) => p.text_muted,
            TerminalTabStatus::Error(_) => p.accent_red,
        };
        let label = format!("{} · {}", tab.title, idx + 1);
        let tab_id = tab.tab_id;

        let mut tab_row = row![
            container(Space::new())
                .width(Length::Fixed(6.5))
                .height(Length::Fixed(6.5))
                .style(theme::status_dot_container(dot_color)),
            text(label)
                .size(11.5)
                .font(if active {
                    theme::FONT_SEMIBOLD
                } else {
                    theme::FONT_MEDIUM
                })
                .wrapping(Wrapping::None)
                .shaping(Shaping::Advanced),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        if panel.tabs.len() > 1 {
            tab_row = tab_row.push(
                button(icons::icon(icons::CLOSE, 10.5, p.text_muted))
                    .padding([1, 3])
                    .style(theme::ghost_button)
                    .on_press(Message::TerminalCloseTab { target, tab_id }),
            );
        }

        tab_strip = tab_strip.push(
            button(tab_row)
                .padding([4, 9])
                .style(theme::segmented_tab_button(active))
                .on_press(Message::TerminalSelectTab { target, index: idx }),
        );
    }

    tab_strip = tab_strip.push(
        button(
            row![
                icons::icon(icons::PLUS, 12.0, p.text_secondary),
                text("新建").size(11.5).wrapping(Wrapping::None),
            ]
            .spacing(3)
            .align_y(Alignment::Center),
        )
        .padding([4, 8])
        .style(theme::ghost_button)
        .on_press(Message::TerminalNewTab { target, cwd: None }),
    );

    let active_tab = panel.active();
    let has_selection = active_tab.is_some_and(|t| t.selected_text().is_some());
    let scrolled_up = active_tab.map(|t| t.scrollback_offset).unwrap_or(0);
    let can_restart = active_tab.is_some_and(|t| {
        matches!(
            t.status,
            TerminalTabStatus::Exited(_) | TerminalTabStatus::Error(_)
        )
    });
    let active_tab_id = active_tab.map(|t| t.tab_id).unwrap_or(0);

    let mut controls = Row::new().spacing(5).align_y(Alignment::Center);

    if scrolled_up > 0 {
        controls = controls.push(
            button(
                text(format!("↑ 回滚 {scrolled_up} 行 · 回到底部"))
                    .size(11)
                    .font(theme::FONT_MEDIUM)
                    .wrapping(Wrapping::None),
            )
            .padding([3, 8])
            .style(theme::chip_button(true))
            .on_press(Message::TerminalScrollToBottom {
                target,
                tab_id: active_tab_id,
            }),
        );
    }

    if can_restart {
        controls = controls.push(
            button(
                row![
                    icons::icon(icons::REFRESH, 11.5, Color::WHITE),
                    text("重启 Shell").size(11.5).wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 9])
            .style(theme::primary_button)
            .on_press(Message::TerminalRestartTab {
                target,
                tab_id: active_tab_id,
            }),
        );
    }

    if has_selection {
        controls = controls.push(
            button(
                row![
                    icons::icon(icons::COPY, 11.5, p.text_secondary),
                    text("复制").size(11.5).wrapping(Wrapping::None),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 8])
            .style(theme::secondary_button)
            .on_press(Message::TerminalCopySelection(target)),
        );
    }

    controls = controls.push(
        button(
            row![
                icons::icon(icons::CLIPBOARD, 11.5, p.text_secondary),
                text("粘贴").size(11.5).wrapping(Wrapping::None),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        )
        .padding([4, 8])
        .style(theme::secondary_button)
        .on_press(Message::TerminalPasteClipboard(target)),
    );

    controls = controls
        .push(
            button(text("A-").size(11).font(theme::FONT_MONO))
                .padding([4, 6])
                .style(theme::ghost_button)
                .on_press(Message::TerminalZoom { target, delta: -1.0 }),
        )
        .push(
            button(text("A+").size(11).font(theme::FONT_MONO))
                .padding([4, 6])
                .style(theme::ghost_button)
                .on_press(Message::TerminalZoom { target, delta: 1.0 }),
        );

    if is_drawer {
        let win_id = target.window_id();
        controls = controls
            .push(
                button(
                    row![
                        icons::icon(icons::SPLIT_WINDOW, 11.5, p.accent_sky),
                        text("弹出窗口").size(11.5).wrapping(Wrapping::None),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([4, 8])
                .style(theme::secondary_button)
                .on_press(Message::SessionPopOutTerminal(win_id)),
            )
            .push(
                button(icons::icon(icons::CLOSE, 13.0, p.text_secondary))
                    .padding([4, 6])
                    .style(theme::ghost_button)
                    .on_press(Message::SessionToggleTerminalDrawer(win_id)),
            );
    }

    let top_bar = row![
        scrollable(tab_strip)
            .direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new().width(3).scroller_width(3),
            ))
            .style(theme::scrollable_style)
            .width(Length::Fill),
        controls,
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let mut col = column![top_bar].spacing(6).height(Length::Fill);

    if let Some(tab) = active_tab {
        let status_banner: Option<(Color, String)> = match &tab.status {
            TerminalTabStatus::Connecting => {
                Some((p.accent_sky, "正在通过加密 QUIC 流启动远端 PTY...".into()))
            }
            TerminalTabStatus::Exited(Some(code)) => Some((
                p.accent_amber,
                format!("远端 Shell 已退出（退出码 {code}），可点击「重启 Shell」重新打开"),
            )),
            TerminalTabStatus::Exited(None) => Some((
                p.accent_amber,
                "远端 Shell 会话已结束，可点击「重启 Shell」重新打开".into(),
            )),
            TerminalTabStatus::Error(err) => Some((p.accent_red, format!("远程终端不可用：{err}"))),
            TerminalTabStatus::Running { .. } => None,
        };

        if let Some((accent, msg)) = status_banner {
            col = col.push(
                container(
                    row![
                        icons::icon(icons::TERMINAL, 13.0, accent),
                        text(msg).size(11.5).color(p.text_primary),
                    ]
                    .spacing(7)
                    .align_y(Alignment::Center),
                )
                .padding([6, 10])
                .width(Length::Fill)
                .style(theme::alert_card_container(accent)),
            );
        }

        let canvas = TerminalCanvas {
            target,
            tab_id: tab.tab_id,
            parser: tab.parser.clone(),
            cols: tab.cols,
            rows: tab.rows,
            scrollback_offset: tab.scrollback_offset,
            selection: tab.selection,
            selecting: tab.selecting,
            focused: panel.focused,
            font_size: panel.font_size,
            ime_preedit: tab.ime_preedit.as_str(),
            accent_border: if panel.focused {
                p.accent_sky
            } else {
                p.border_subtle
            },
        };
        col = col.push(Element::from(canvas));

        // Compact status footer with cwd, dimensions & shortcut hint
        let (cwd_text, dim_text) = match &tab.status {
            TerminalTabStatus::Running { cwd, .. } => (
                cwd.as_str(),
                format!("{}×{}", tab.cols, tab.rows),
            ),
            _ => ("", format!("{}×{}", tab.cols, tab.rows)),
        };
        let copy_hint = if cfg!(target_os = "macos") {
            "⌘C 复制 · ⌘V 粘贴 · Ctrl+C 中断"
        } else {
            "Ctrl+Shift+C/V 复制粘贴 · Ctrl+C 中断"
        };
        col = col.push(
            row![
                container(
                    text(cwd_text)
                        .size(10.5)
                        .font(theme::FONT_MONO)
                        .color(p.text_muted)
                        .wrapping(Wrapping::None)
                        .shaping(Shaping::Advanced),
                )
                .clip(true)
                .width(Length::Fill),
                text(copy_hint)
                    .size(10.5)
                    .color(p.text_muted)
                    .wrapping(Wrapping::None),
                text("·").size(10.5).color(p.text_muted),
                text(dim_text)
                    .size(10.5)
                    .font(theme::FONT_MONO)
                    .color(p.text_secondary)
                    .wrapping(Wrapping::None),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
    }

    col.into()
}

// ============================================================================
// Custom Iced Terminal Canvas Widget
// ============================================================================

#[derive(Default)]
struct TerminalCanvasState {
    cached_font_bits: u32,
    cell_w: f32,
    cell_h: f32,
    last_reported_grid: Option<(u16, u16)>,
}

impl TerminalCanvasState {
    fn ensure_metrics(&mut self, font_size: f32) -> (f32, f32) {
        let bits = font_size.to_bits();
        if self.cached_font_bits != bits || self.cell_w <= 0.0 {
            let sample = adv_text::Text {
                content: "MMMMMMMMMM",
                bounds: Size::INFINITE,
                size: Pixels(font_size),
                line_height: LineHeight::Relative(1.32),
                font: theme::FONT_MONO,
                align_x: adv_text::Alignment::Left,
                align_y: alignment::Vertical::Top,
                shaping: Shaping::Basic,
                wrapping: Wrapping::None,
            };
            let para =
                <iced::Renderer as adv_text::Renderer>::Paragraph::with_text(sample);
            let measured = para.min_width() / 10.0;
            self.cell_w = if measured.is_finite() && measured >= 4.0 {
                measured
            } else {
                (font_size * 0.6).max(6.0)
            };
            self.cell_h = (font_size * 1.32).ceil().max(12.0);
            self.cached_font_bits = bits;
        }
        (self.cell_w, self.cell_h)
    }
}

struct TerminalCanvas<'a> {
    target: TerminalTarget,
    tab_id: u64,
    parser: Arc<Mutex<vt100::Parser>>,
    cols: u16,
    rows: u16,
    scrollback_offset: usize,
    selection: Option<TerminalSelection>,
    selecting: bool,
    focused: bool,
    font_size: f32,
    ime_preedit: &'a str,
    accent_border: Color,
}

impl<'a> TerminalCanvas<'a> {
    fn point_to_cell(
        bounds: Rectangle,
        pos: Point,
        cell_w: f32,
        cell_h: f32,
        cols: u16,
        rows: u16,
    ) -> TerminalCellPos {
        let rel_x = (pos.x - bounds.x - CANVAS_PAD_X).max(0.0);
        let rel_y = (pos.y - bounds.y - CANVAS_PAD_Y).max(0.0);
        let col = ((rel_x / cell_w).floor() as usize).min(cols.saturating_sub(1) as usize);
        let row = ((rel_y / cell_h).floor() as usize).min(rows.saturating_sub(1) as usize);
        TerminalCellPos { row, col }
    }
}

impl<'a> Widget<Message, Theme, iced::Renderer> for TerminalCanvas<'a> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<TerminalCanvasState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(TerminalCanvasState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.max())
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<TerminalCanvasState>();
        let (cell_w, cell_h) = state.ensure_metrics(self.font_size);
        let bounds = layout.bounds();

        // Keep PTY grid dimensions synced with available canvas bounds
        let inner_w = (bounds.width - CANVAS_PAD_X * 2.0).max(cell_w * 20.0);
        let inner_h = (bounds.height - CANVAS_PAD_Y * 2.0).max(cell_h * 6.0);
        let fit_cols = ((inner_w / cell_w).floor() as u16).clamp(20, 500);
        let fit_rows = ((inner_h / cell_h).floor() as u16).clamp(6, 200);
        if (fit_cols, fit_rows) != (self.cols, self.rows)
            && state.last_reported_grid != Some((fit_cols, fit_rows))
        {
            state.last_reported_grid = Some((fit_cols, fit_rows));
            shell.publish(Message::TerminalResized {
                target: self.target,
                tab_id: self.tab_id,
                cols: fit_cols,
                rows: fit_rows,
            });
        }

        // Enable OS-native IME positioned at the active terminal cursor when focused
        if self.focused {
            let (cur_row, cur_col) = self.parser.lock().screen().cursor_position();
            let cursor_rect = Rectangle {
                x: bounds.x + CANVAS_PAD_X + (cur_col as f32) * cell_w,
                y: bounds.y + CANVAS_PAD_Y + (cur_row as f32) * cell_h,
                width: cell_w.max(2.0),
                height: cell_h,
            };
            shell.request_input_method::<&str>(&InputMethod::Enabled {
                cursor: cursor_rect,
                purpose: Purpose::Normal,
                preedit: None,
            });
        }

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(pos) = cursor.position_over(bounds) {
                    let cell = Self::point_to_cell(bounds, pos, cell_w, cell_h, self.cols, self.rows);
                    shell.publish(Message::TerminalFocus(self.target, true));
                    shell.publish(Message::TerminalSelectionStart {
                        target: self.target,
                        tab_id: self.tab_id,
                        pos: cell,
                    });
                    shell.capture_event();
                } else if self.focused && matches!(self.target, TerminalTarget::SessionDrawer(_)) {
                    // Clicking outside the in-session terminal drawer returns keyboard focus to desktop
                    shell.publish(Message::TerminalFocus(self.target, false));
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) if self.selecting => {
                if let Some(pos) = cursor.position() {
                    let cell = Self::point_to_cell(bounds, pos, cell_w, cell_h, self.cols, self.rows);
                    shell.publish(Message::TerminalSelectionUpdate {
                        target: self.target,
                        tab_id: self.tab_id,
                        pos: cell,
                    });
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) if self.selecting => {
                shell.publish(Message::TerminalSelectionEnd {
                    target: self.target,
                    tab_id: self.tab_id,
                });
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                if cursor.position_over(bounds).is_some() {
                    let lines = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => (*y * 3.0).round() as isize,
                        mouse::ScrollDelta::Pixels { y, .. } => (*y / cell_h).round() as isize,
                    };
                    if lines != 0 {
                        shell.publish(Message::TerminalScroll {
                            target: self.target,
                            tab_id: self.tab_id,
                            delta_lines: lines,
                        });
                        shell.capture_event();
                    }
                }
            }
            Event::InputMethod(ime_ev) if self.focused => {
                match ime_ev {
                    input_method::Event::Preedit(txt, _) => {
                        shell.publish(Message::TerminalImePreedit {
                            target: self.target,
                            tab_id: self.tab_id,
                            text: txt.clone(),
                        });
                        shell.capture_event();
                    }
                    input_method::Event::Commit(txt) => {
                        shell.publish(Message::TerminalImeCommit {
                            target: self.target,
                            tab_id: self.tab_id,
                            text: txt.clone(),
                        });
                        shell.capture_event();
                    }
                    input_method::Event::Closed => {
                        shell.publish(Message::TerminalImeClosed {
                            target: self.target,
                            tab_id: self.tab_id,
                        });
                        shell.capture_event();
                    }
                    input_method::Event::Opened => {}
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if cursor.position_over(layout.bounds()).is_some() {
            mouse::Interaction::Text
        } else {
            mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(clip) = bounds.intersection(viewport) else {
            return;
        };

        let cached = tree.state.downcast_ref::<TerminalCanvasState>();
        let cell_w = if cached.cell_w > 0.0 {
            cached.cell_w
        } else {
            (self.font_size * 0.6).max(6.0)
        };
        let cell_h = if cached.cell_h > 0.0 {
            cached.cell_h
        } else {
            (self.font_size * 1.32).ceil().max(12.0)
        };

        // Terminal container backdrop & focus border
        renderer.fill_quad(
            Quad {
                bounds,
                border: Border {
                    color: self.accent_border,
                    width: if self.focused { 1.5 } else { 1.0 },
                    radius: 8.0.into(),
                },
                shadow: Shadow::default(),
                snap: true,
            },
            Background::Color(TERM_BG),
        );

        let origin_x = bounds.x + CANVAS_PAD_X;
        let origin_y = bounds.y + CANVAS_PAD_Y;

        let mut guard = self.parser.lock();
        guard.set_scrollback(self.scrollback_offset);
        let screen = guard.screen();
        let (rows, cols) = screen.size();
        let (cur_row, cur_col) = screen.cursor_position();
        let show_cursor = self.scrollback_offset == 0 && !screen.hide_cursor();
        let selection = self.selection.filter(|s| !s.is_single_cell());

        let line_height = LineHeight::Absolute(Pixels(cell_h));

        for row in 0..rows as usize {
            let y = origin_y + (row as f32) * cell_h;
            if y > clip.y + clip.height {
                break;
            }
            if y + cell_h < clip.y {
                continue;
            }

            // Pass 1: coalesced background & selection quads
            let mut run_bg: Option<(usize, usize, Color)> = None;
            for col in 0..cols as usize {
                let Some(cell) = screen.cell(row as u16, col as u16) else {
                    continue;
                };
                let is_selected = selection.is_some_and(|s| s.contains(row, col));
                let bg = if is_selected {
                    Some(TERM_SELECTION_BG)
                } else {
                    let (_, cell_bg) = resolve_cell_colors(cell);
                    (cell_bg != TERM_BG).then_some(cell_bg)
                };

                match (run_bg, bg) {
                    (Some((start, end, prev_c)), Some(c)) if prev_c == c && end == col => {
                        run_bg = Some((start, col + 1, prev_c));
                    }
                    (Some((start, end, prev_c)), next) => {
                        renderer.fill_quad(
                            Quad {
                                bounds: Rectangle {
                                    x: origin_x + (start as f32) * cell_w,
                                    y,
                                    width: ((end - start) as f32) * cell_w,
                                    height: cell_h,
                                },
                                border: Border::default(),
                                shadow: Shadow::default(),
                                snap: true,
                            },
                            Background::Color(prev_c),
                        );
                        run_bg = next.map(|c| (col, col + 1, c));
                    }
                    (None, Some(c)) => {
                        run_bg = Some((col, col + 1, c));
                    }
                    (None, None) => {}
                }
            }
            if let Some((start, end, prev_c)) = run_bg {
                renderer.fill_quad(
                    Quad {
                        bounds: Rectangle {
                            x: origin_x + (start as f32) * cell_w,
                            y,
                            width: ((end - start) as f32) * cell_w,
                            height: cell_h,
                        },
                        border: Border::default(),
                        shadow: Shadow::default(),
                        snap: true,
                    },
                    Background::Color(prev_c),
                );
            }

            // Pass 2: coalesced text runs (flush on style change or wide CJK cell to preserve exact grid alignment)
            let mut run_start_col = 0usize;
            let mut run_text = String::new();
            let mut run_style: Option<(Color, bool, bool)> = None;

            let flush_run = |renderer: &mut iced::Renderer,
                             start_col: usize,
                             text_buf: &mut String,
                             style: Option<(Color, bool, bool)>| {
                if text_buf.is_empty() {
                    return;
                }
                let Some((fg, bold, italic)) = style else {
                    text_buf.clear();
                    return;
                };
                if text_buf.chars().all(|c| c == ' ') {
                    text_buf.clear();
                    return;
                }
                let content = std::mem::take(text_buf);
                let font = Font {
                    weight: if bold { Weight::Bold } else { Weight::Normal },
                    style: if italic {
                        FontStyle::Italic
                    } else {
                        FontStyle::Normal
                    },
                    ..theme::FONT_MONO
                };
                renderer.fill_text(
                    adv_text::Text {
                        content,
                        bounds: Size::new(bounds.width, cell_h),
                        size: Pixels(self.font_size),
                        line_height,
                        font,
                        align_x: adv_text::Alignment::Left,
                        align_y: alignment::Vertical::Top,
                        shaping: Shaping::Advanced,
                        wrapping: Wrapping::None,
                    },
                    Point::new(origin_x + (start_col as f32) * cell_w, y),
                    fg,
                    clip,
                );
            };

            for col in 0..cols as usize {
                let Some(cell) = screen.cell(row as u16, col as u16) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let (fg, _) = resolve_cell_colors(cell);
                let style_key = (fg, cell.bold(), cell.italic());

                if cell.underline() {
                    let span_cols = if cell.is_wide() { 2.0 } else { 1.0 };
                    renderer.fill_quad(
                        Quad {
                            bounds: Rectangle {
                                x: origin_x + (col as f32) * cell_w,
                                y: y + cell_h - 2.0,
                                width: span_cols * cell_w,
                                height: 1.0,
                            },
                            border: Border::default(),
                            shadow: Shadow::default(),
                            snap: true,
                        },
                        Background::Color(fg),
                    );
                }

                let contents = cell.contents();
                if cell.is_wide() {
                    flush_run(renderer, run_start_col, &mut run_text, run_style);
                    run_style = None;
                    if !contents.is_empty() {
                        let font = Font {
                            weight: if cell.bold() {
                                Weight::Bold
                            } else {
                                Weight::Normal
                            },
                            style: if cell.italic() {
                                FontStyle::Italic
                            } else {
                                FontStyle::Normal
                            },
                            ..theme::FONT_MONO
                        };
                        renderer.fill_text(
                            adv_text::Text {
                                content: contents,
                                bounds: Size::new(cell_w * 2.5, cell_h),
                                size: Pixels(self.font_size),
                                line_height,
                                font,
                                align_x: adv_text::Alignment::Left,
                                align_y: alignment::Vertical::Top,
                                shaping: Shaping::Advanced,
                                wrapping: Wrapping::None,
                            },
                            Point::new(origin_x + (col as f32) * cell_w, y),
                            fg,
                            clip,
                        );
                    }
                    continue;
                }

                if run_style != Some(style_key) {
                    flush_run(renderer, run_start_col, &mut run_text, run_style);
                    run_start_col = col;
                    run_style = Some(style_key);
                }
                if contents.is_empty() {
                    run_text.push(' ');
                } else {
                    run_text.push_str(&contents);
                }
            }
            flush_run(renderer, run_start_col, &mut run_text, run_style);
        }

        // Pass 3: terminal cursor
        if show_cursor && cur_row < rows && cur_col < cols {
            let cx = origin_x + (cur_col as f32) * cell_w;
            let cy = origin_y + (cur_row as f32) * cell_h;
            let cursor_bounds = Rectangle {
                x: cx,
                y: cy,
                width: cell_w,
                height: cell_h,
            };
            if self.focused {
                renderer.fill_quad(
                    Quad {
                        bounds: cursor_bounds,
                        border: Border {
                            radius: 2.0.into(),
                            ..Border::default()
                        },
                        shadow: Shadow::default(),
                        snap: true,
                    },
                    Background::Color(TERM_CURSOR_BG),
                );
                if let Some(cell) = screen.cell(cur_row, cur_col) {
                    let ch = cell.contents();
                    if !ch.is_empty() {
                        renderer.fill_text(
                            adv_text::Text {
                                content: ch,
                                bounds: Size::new(cell_w * 2.0, cell_h),
                                size: Pixels(self.font_size),
                                line_height,
                                font: theme::FONT_MONO,
                                align_x: adv_text::Alignment::Left,
                                align_y: alignment::Vertical::Top,
                                shaping: Shaping::Advanced,
                                wrapping: Wrapping::None,
                            },
                            Point::new(cx, cy),
                            TERM_CURSOR_FG,
                            clip,
                        );
                    }
                }
            } else {
                renderer.fill_quad(
                    Quad {
                        bounds: cursor_bounds,
                        border: Border {
                            color: TERM_CURSOR_BG,
                            width: 1.0,
                            radius: 2.0.into(),
                        },
                        shadow: Shadow::default(),
                        snap: true,
                    },
                    Background::Color(Color::TRANSPARENT),
                );
            }

            // IME preedit pill right at cursor
            if !self.ime_preedit.is_empty() {
                let pill_w = ((self.ime_preedit.chars().count() as f32) * cell_w * 1.4 + 16.0)
                    .min(bounds.width - 16.0)
                    .max(40.0);
                let pill_x = cx.min((bounds.x + bounds.width - pill_w - 8.0).max(bounds.x + 8.0));
                let pill_bounds = Rectangle {
                    x: pill_x,
                    y: cy,
                    width: pill_w,
                    height: cell_h + 4.0,
                };
                renderer.fill_quad(
                    Quad {
                        bounds: pill_bounds,
                        border: Border {
                            color: TERM_CURSOR_BG,
                            width: 1.0,
                            radius: 4.0.into(),
                        },
                        shadow: Shadow::default(),
                        snap: true,
                    },
                    Background::Color(Color::from_rgb(0.082, 0.125, 0.220)),
                );
                renderer.fill_text(
                    adv_text::Text {
                        content: self.ime_preedit.to_string(),
                        bounds: Size::new(pill_w - 8.0, cell_h),
                        size: Pixels(self.font_size),
                        line_height,
                        font: theme::FONT_MONO,
                        align_x: adv_text::Alignment::Left,
                        align_y: alignment::Vertical::Top,
                        shaping: Shaping::Advanced,
                        wrapping: Wrapping::None,
                    },
                    Point::new(pill_x + 5.0, cy + 2.0),
                    TERM_FG,
                    clip,
                );
            }
        }
    }
}

impl<'a> From<TerminalCanvas<'a>> for Element<'a, Message> {
    fn from(canvas: TerminalCanvas<'a>) -> Self {
        Element::new(canvas)
    }
}

fn resolve_cell_colors(cell: &vt100::Cell) -> (Color, Color) {
    let mut fg = vt100_color_to_iced(cell.fgcolor(), true);
    let mut bg = vt100_color_to_iced(cell.bgcolor(), false);
    if cell.inverse() {
        std::mem::swap(&mut fg, &mut bg);
    }
    (fg, bg)
}

fn vt100_color_to_iced(c: vt100::Color, is_fg: bool) -> Color {
    match c {
        vt100::Color::Default => {
            if is_fg {
                TERM_FG
            } else {
                TERM_BG
            }
        }
        vt100::Color::Idx(idx) => ansi_256_color(idx),
        vt100::Color::Rgb(r, g, b) => Color::from_rgb8(r, g, b),
    }
}

fn ansi_256_color(idx: u8) -> Color {
    const ANSI_16: [(u8, u8, u8); 16] = [
        (30, 41, 59),    // 0 Black (Slate 800)
        (248, 113, 113), // 1 Red
        (52, 211, 153),  // 2 Green
        (251, 191, 36),  // 3 Yellow
        (96, 165, 250),  // 4 Blue
        (192, 132, 252), // 5 Magenta
        (34, 211, 238),  // 6 Cyan
        (226, 232, 240), // 7 White
        (100, 116, 139), // 8 Bright Black
        (252, 165, 165), // 9 Bright Red
        (110, 231, 183), // 10 Bright Green
        (253, 224, 71),  // 11 Bright Yellow
        (147, 197, 253), // 12 Bright Blue
        (216, 180, 254), // 13 Bright Magenta
        (103, 232, 249), // 14 Bright Cyan
        (248, 250, 252), // 15 Bright White
    ];
    if idx < 16 {
        let (r, g, b) = ANSI_16[idx as usize];
        return Color::from_rgb8(r, g, b);
    }
    if idx < 232 {
        let v = idx - 16;
        let r = v / 36;
        let g = (v % 36) / 6;
        let b = v % 6;
        let to_u8 = |c: u8| if c == 0 { 0 } else { 55 + c * 40 };
        return Color::from_rgb8(to_u8(r), to_u8(g), to_u8(b));
    }
    let gray = 8 + (idx - 232) * 10;
    Color::from_rgb8(gray, gray, gray)
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
enum QueryScanState {
    #[default]
    Normal,
    Esc,
    Csi,
    Osc,
    OscEsc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalQueryKind {
    DsrCursor,
    DecxcprCursor,
    DsrStatus,
    Da1,
    Da2,
    Osc10Bel,
    Osc11Bel,
    Osc10St,
    Osc11St,
}

/// Incremental VT100/ANSI query responder paired with `vt100::Parser` (which only updates the
/// screen buffer and does not generate replies). Handles queries emitted by Windows ConPTY,
/// PowerShell/PSReadLine, fish, starship, fzf, vim/nvim, and tmux.
#[derive(Default)]
struct TerminalQueryScanner {
    state: QueryScanState,
    buf: Vec<u8>,
    overflowed: bool,
}

impl TerminalQueryScanner {
    fn process_with_replies(
        &mut self,
        parser: &mut vt100::Parser,
        bytes: &[u8],
    ) -> Vec<Vec<u8>> {
        let mut replies = Vec::new();
        let mut fed_until = 0usize;

        for (idx, &b) in bytes.iter().enumerate() {
            if let Some(query) = self.feed_byte(b) {
                parser.process(&bytes[fed_until..=idx]);
                fed_until = idx + 1;
                replies.push(Self::encode_reply(query, parser.screen()));
            }
        }

        if fed_until < bytes.len() {
            parser.process(&bytes[fed_until..]);
        }

        replies
    }

    fn feed_byte(&mut self, b: u8) -> Option<TerminalQueryKind> {
        match self.state {
            QueryScanState::Normal => {
                if b == 0x1b {
                    self.state = QueryScanState::Esc;
                }
                None
            }
            QueryScanState::Esc => match b {
                b'[' => {
                    self.buf.clear();
                    self.overflowed = false;
                    self.state = QueryScanState::Csi;
                    None
                }
                b']' => {
                    self.buf.clear();
                    self.overflowed = false;
                    self.state = QueryScanState::Osc;
                    None
                }
                0x1b => None,
                _ => {
                    self.state = QueryScanState::Normal;
                    None
                }
            },
            QueryScanState::Csi => match b {
                0x20..=0x3f => {
                    if self.buf.len() < 32 {
                        self.buf.push(b);
                    } else {
                        self.overflowed = true;
                    }
                    None
                }
                0x40..=0x7e => {
                    let query = if self.overflowed {
                        None
                    } else {
                        match (self.buf.as_slice(), b) {
                            (b"6", b'n') => Some(TerminalQueryKind::DsrCursor),
                            (b"?6", b'n') => Some(TerminalQueryKind::DecxcprCursor),
                            (b"5", b'n') => Some(TerminalQueryKind::DsrStatus),
                            (b"", b'c') | (b"0", b'c') => Some(TerminalQueryKind::Da1),
                            (b">", b'c') | (b">0", b'c') => Some(TerminalQueryKind::Da2),
                            _ => None,
                        }
                    };
                    self.buf.clear();
                    self.overflowed = false;
                    self.state = QueryScanState::Normal;
                    query
                }
                0x1b => {
                    self.buf.clear();
                    self.overflowed = false;
                    self.state = QueryScanState::Esc;
                    None
                }
                0x00..=0x1a | 0x1c..=0x1f => None,
                _ => {
                    self.buf.clear();
                    self.overflowed = false;
                    self.state = QueryScanState::Normal;
                    None
                }
            },
            QueryScanState::Osc => match b {
                0x07 => {
                    let query = if self.overflowed {
                        None
                    } else {
                        match self.buf.as_slice() {
                            b"10;?" => Some(TerminalQueryKind::Osc10Bel),
                            b"11;?" => Some(TerminalQueryKind::Osc11Bel),
                            _ => None,
                        }
                    };
                    self.buf.clear();
                    self.overflowed = false;
                    self.state = QueryScanState::Normal;
                    query
                }
                0x1b => {
                    self.state = QueryScanState::OscEsc;
                    None
                }
                0x00..=0x06 | 0x08..=0x1a | 0x1c..=0x1f => {
                    self.buf.clear();
                    self.overflowed = false;
                    self.state = QueryScanState::Normal;
                    None
                }
                _ => {
                    if self.buf.len() < 32 {
                        self.buf.push(b);
                    } else {
                        self.overflowed = true;
                    }
                    None
                }
            },
            QueryScanState::OscEsc => match b {
                b'\\' => {
                    let query = if self.overflowed {
                        None
                    } else {
                        match self.buf.as_slice() {
                            b"10;?" => Some(TerminalQueryKind::Osc10St),
                            b"11;?" => Some(TerminalQueryKind::Osc11St),
                            _ => None,
                        }
                    };
                    self.buf.clear();
                    self.overflowed = false;
                    self.state = QueryScanState::Normal;
                    query
                }
                b'[' => {
                    self.buf.clear();
                    self.overflowed = false;
                    self.state = QueryScanState::Csi;
                    None
                }
                b']' => {
                    self.buf.clear();
                    self.overflowed = false;
                    self.state = QueryScanState::Osc;
                    None
                }
                0x1b => {
                    self.buf.clear();
                    self.overflowed = false;
                    self.state = QueryScanState::Esc;
                    None
                }
                _ => {
                    self.buf.clear();
                    self.overflowed = false;
                    self.state = QueryScanState::Normal;
                    None
                }
            },
        }
    }

    fn encode_reply(query: TerminalQueryKind, screen: &vt100::Screen) -> Vec<u8> {
        let (row, col) = screen.cursor_position();
        let row1 = row.saturating_add(1);
        let col1 = col.saturating_add(1);
        match query {
            TerminalQueryKind::DsrCursor => format!("\x1b[{row1};{col1}R").into_bytes(),
            TerminalQueryKind::DecxcprCursor => format!("\x1b[?{row1};{col1}R").into_bytes(),
            TerminalQueryKind::DsrStatus => b"\x1b[0n".to_vec(),
            TerminalQueryKind::Da1 => b"\x1b[?1;2c".to_vec(),
            TerminalQueryKind::Da2 => b"\x1b[>0;10;1c".to_vec(),
            TerminalQueryKind::Osc10Bel => b"\x1b]10;rgb:e2e2/e8e8/f0f0\x07".to_vec(),
            TerminalQueryKind::Osc11Bel => b"\x1b]11;rgb:0a0a/0f0f/1c1c\x07".to_vec(),
            TerminalQueryKind::Osc10St => b"\x1b]10;rgb:e2e2/e8e8/f0f0\x1b\\".to_vec(),
            TerminalQueryKind::Osc11St => b"\x1b]11;rgb:0a0a/0f0f/1c1c\x1b\\".to_vec(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_multiline_selection_cleanly() {
        let mut parser = vt100::Parser::new(4, 20, 100);
        parser.process(b"hello world\r\nsecond line\r\nthird");
        let sel = TerminalSelection {
            start: TerminalCellPos { row: 0, col: 6 },
            end: TerminalCellPos { row: 1, col: 5 },
        };
        assert_eq!(extract_selected_text(parser.screen(), sel), "world\nsecond");
    }

    #[test]
    fn responds_to_dsr_da_and_osc_queries_across_split_chunks() {
        let mut parser = vt100::Parser::new(24, 80, 100);
        let mut scanner = TerminalQueryScanner::default();

        // Cursor move + DSR 6n split across two chunks, followed by text
        let r1 = scanner.process_with_replies(&mut parser, b"\x1b[4;9H\x1b[6");
        assert!(r1.is_empty());
        let r2 = scanner.process_with_replies(&mut parser, b"nhello\x1b[?6n");
        assert_eq!(
            r2,
            vec![b"\x1b[4;9R".to_vec(), b"\x1b[?4;14R".to_vec()]
        );

        // Operating status, DA1, DA2, and OSC 10/11 (BEL & ST)
        let r3 = scanner.process_with_replies(
            &mut parser,
            b"\x1b[5n\x1b[c\x1b[0c\x1b[>c\x1b]10;?\x07\x1b]11;?\x1b\\",
        );
        assert_eq!(
            r3,
            vec![
                b"\x1b[0n".to_vec(),
                b"\x1b[?1;2c".to_vec(),
                b"\x1b[?1;2c".to_vec(),
                b"\x1b[>0;10;1c".to_vec(),
                b"\x1b]10;rgb:e2e2/e8e8/f0f0\x07".to_vec(),
                b"\x1b]11;rgb:0a0a/0f0f/1c1c\x1b\\".to_vec(),
            ]
        );

        // UTF-8 multibyte text containing 0x9b (e.g. "›" = E2 80 BA, "›" / CJK) must not false-trigger
        let r4 = scanner.process_with_replies(&mut parser, "中文测试 \u{203a} 正常输出".as_bytes());
        assert!(r4.is_empty());
    }
}
