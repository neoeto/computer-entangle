pub mod ime;
pub mod pipeline;

use std::sync::Arc;
use std::time::{Duration, Instant};

use entangle_media::DecodedFrame;
use entangle_proto::{
    CursorShape, GesturePhase, InputEvent, MouseButton, NavigationGesture, NormalizedPoint,
    ScrollUnit,
};
use iced::mouse::{self, Cursor, ScrollDelta};
use iced::widget::shader::{self, Action};
use iced::{Event, Point, Rectangle, window};

use crate::message::Message;
use crate::native_gestures::{NativeCanvasSlot, SideButtonMode};
use crate::renderer::pipeline::{
    AnnotationOverlayFrame, VideoFramePrimitive, ViewScaleMode, compute_video_layout,
};

/// Map a point in top-left logical window coordinates into `[0.0, 1.0]` normalized video space
/// inside `bounds`, matching the GPU video quad layout.
pub fn map_logical_point_to_normalized(
    window_pos: Point,
    bounds: Rectangle,
    frame_dims: Option<(f32, f32)>,
    scale_mode: ViewScaleMode,
    pan: (f32, f32),
    scale_factor: f32,
) -> Option<(f32, f32)> {
    if !bounds.contains(window_pos) {
        return None;
    }
    let rel_x = window_pos.x - bounds.x;
    let rel_y = window_pos.y - bounds.y;
    let sf = scale_factor.max(0.5);
    let phys_canvas_w = (bounds.width * sf).round().max(1.0);
    let phys_canvas_h = (bounds.height * sf).round().max(1.0);

    let (vw, vh) = frame_dims.unwrap_or((phys_canvas_w, phys_canvas_h));
    let layout = compute_video_layout(phys_canvas_w, phys_canvas_h, vw, vh, scale_mode, pan);
    if layout.dst_w <= 1.0 || layout.dst_h <= 1.0 {
        return None;
    }

    let phys_x = rel_x * sf;
    let phys_y = rel_y * sf;
    let local_u = ((phys_x - layout.pad_x) / layout.dst_w).clamp(0.0, 1.0);
    let local_v = ((phys_y - layout.pad_y) / layout.dst_h).clamp(0.0, 1.0);

    let nx = (layout.uv_rect[0] + local_u * (layout.uv_rect[2] - layout.uv_rect[0])).clamp(0.0, 1.0);
    let ny = (layout.uv_rect[1] + local_v * (layout.uv_rect[3] - layout.uv_rect[1])).clamp(0.0, 1.0);
    Some((nx, ny))
}

/// Interactive GPU video canvas widget capturing pointer events directly in aspect-fitted or 1:1 panned space.
pub struct VideoCanvasProgram {
    pub window_id: window::Id,
    pub session_key: u64,
    pub display_id: u32,
    pub frame: Option<Arc<DecodedFrame>>,
    pub annotation_frame: Option<Arc<AnnotationOverlayFrame>>,
    pub annotation_mode: bool,
    pub chat_focused: bool,
    pub scale_mode: ViewScaleMode,
    pub pan: (f32, f32),
    pub scale_factor: f32,
    pub sharpen_enabled: bool,
    pub remote_cursor: (bool, CursorShape),
    pub view_only: bool,
    pub trackpad_gestures: bool,
    pub side_button_mode: SideButtonMode,
    pub native_canvas_slot: NativeCanvasSlot,
}

#[derive(Default)]
pub struct CanvasState {
    /// Active middle-mouse drag panning state in `Original` (1:1) mode.
    panning_origin: Option<(Point, (f32, f32))>,
    /// Active left-button annotation drawing drag.
    annotating: bool,
    last_annot_emit: Option<Instant>,
}

impl VideoCanvasProgram {
    fn sync_native_target(&self, bounds: Rectangle) {
        let mut t = self.native_canvas_slot.lock();
        t.bounds = bounds;
        t.capture_enabled = !self.view_only && !self.annotation_mode;
        t.gestures_enabled = self.trackpad_gestures;
        t.scale_factor = self.scale_factor;
    }

    fn map_cursor_to_normalized(
        &self,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<(f32, f32)> {
        let window_pos = cursor.position()?;
        let frame_dims = self
            .frame
            .as_ref()
            .map(|f| (f.width as f32, f.height as f32));
        map_logical_point_to_normalized(
            window_pos,
            bounds,
            frame_dims,
            self.scale_mode,
            self.pan,
            self.scale_factor,
        )
    }

    fn cursor_over_video_quad(&self, bounds: Rectangle, cursor: Cursor) -> bool {
        let Some(frame) = &self.frame else {
            return false;
        };
        let Some(pos) = cursor.position_in(bounds) else {
            return false;
        };
        let sf = self.scale_factor.max(0.5);
        let phys_canvas_w = (bounds.width * sf).round().max(1.0);
        let phys_canvas_h = (bounds.height * sf).round().max(1.0);
        let layout = compute_video_layout(
            phys_canvas_w,
            phys_canvas_h,
            frame.width as f32,
            frame.height as f32,
            self.scale_mode,
            self.pan,
        );
        if layout.dst_w <= 1.0 || layout.dst_h <= 1.0 {
            return false;
        }
        let phys_x = pos.x * sf;
        let phys_y = pos.y * sf;
        phys_x >= layout.pad_x
            && phys_x <= layout.pad_x + layout.dst_w
            && phys_y >= layout.pad_y
            && phys_y <= layout.pad_y + layout.dst_h
    }

    /// In 1:1 Original mode when remote frame exceeds local canvas, gently pan when cursor moves
    /// into the outer 10% edge zone so the user can reach corners without switching modes.
    fn compute_edge_pan(&self, bounds: Rectangle, cursor: Cursor) -> Option<(f32, f32)> {
        if self.scale_mode != ViewScaleMode::Original {
            return None;
        }
        let frame = self.frame.as_ref()?;
        let sf = self.scale_factor.max(0.5);
        let phys_w = bounds.width * sf;
        let phys_h = bounds.height * sf;
        if frame.width as f32 <= phys_w + 1.0 && frame.height as f32 <= phys_h + 1.0 {
            return None;
        }
        let pos = cursor.position_in(bounds)?;
        let rx = (pos.x / bounds.width.max(1.0)).clamp(0.0, 1.0);
        let ry = (pos.y / bounds.height.max(1.0)).clamp(0.0, 1.0);

        let margin = 0.08;
        let mut px = self.pan.0;
        let mut py = self.pan.1;
        let mut changed = false;

        if frame.width as f32 > phys_w + 1.0 {
            if rx < margin {
                let t = (margin - rx) / margin;
                px = (px - 0.04 * t).clamp(0.0, 1.0);
                changed = true;
            } else if rx > 1.0 - margin {
                let t = (rx - (1.0 - margin)) / margin;
                px = (px + 0.04 * t).clamp(0.0, 1.0);
                changed = true;
            }
        }
        if frame.height as f32 > phys_h + 1.0 {
            if ry < margin {
                let t = (margin - ry) / margin;
                py = (py - 0.04 * t).clamp(0.0, 1.0);
                changed = true;
            } else if ry > 1.0 - margin {
                let t = (ry - (1.0 - margin)) / margin;
                py = (py + 0.04 * t).clamp(0.0, 1.0);
                changed = true;
            }
        }
        if changed && ((px - self.pan.0).abs() > 1e-4 || (py - self.pan.1).abs() > 1e-4) {
            Some((px, py))
        } else {
            None
        }
    }
}

impl shader::Program<Message> for VideoCanvasProgram {
    type State = CanvasState;
    type Primitive = VideoFramePrimitive;

    fn draw(
        &self,
        _state: &Self::State,
        _cursor: Cursor,
        bounds: Rectangle,
    ) -> Self::Primitive {
        self.sync_native_target(bounds);
        VideoFramePrimitive {
            session_key: self.session_key,
            frame: self.frame.clone(),
            annotation: self.annotation_frame.clone(),
            scale_mode: self.scale_mode,
            pan: self.pan,
            sharpen_enabled: self.sharpen_enabled,
        }
    }

    fn update(
        &self,
        state: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<Message>> {
        self.sync_native_target(bounds);
        let Event::Mouse(mouse_event) = event else {
            return None;
        };

        match mouse_event {
            mouse::Event::CursorMoved { .. } => {
                // Active middle-button drag panning in 1:1 Original mode
                if let Some((origin, start_pan)) = state.panning_origin
                    && let Some(pos) = cursor.position_in(bounds)
                    && let Some(frame) = &self.frame
                {
                    let sf = self.scale_factor.max(0.5);
                    let excess_x = (frame.width as f32 - bounds.width * sf).max(1.0);
                    let excess_y = (frame.height as f32 - bounds.height * sf).max(1.0);
                    let dx = (origin.x - pos.x) * sf / excess_x;
                    let dy = (origin.y - pos.y) * sf / excess_y;
                    let new_pan = (
                        (start_pan.0 + dx).clamp(0.0, 1.0),
                        (start_pan.1 + dy).clamp(0.0, 1.0),
                    );
                    return Some(
                        Action::publish(Message::SessionSetPan(self.window_id, new_pan))
                            .and_capture(),
                    );
                }

                if let Some(new_pan) = self.compute_edge_pan(bounds, cursor) {
                    return Some(Action::publish(Message::SessionSetPan(
                        self.window_id,
                        new_pan,
                    )));
                }

                if self.annotation_mode {
                    if state.annotating
                        && let Some((nx, ny)) = self.map_cursor_to_normalized(bounds, cursor)
                    {
                        let now = Instant::now();
                        let should_emit = state
                            .last_annot_emit
                            .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_millis(24));
                        if should_emit {
                            state.last_annot_emit = Some(now);
                            return Some(
                                Action::publish(Message::SessionAnnotationMove {
                                    window_id: self.window_id,
                                    point: NormalizedPoint::new(nx, ny),
                                })
                                .and_capture(),
                            );
                        }
                        return Some(Action::capture());
                    }
                    return None;
                }

                if self.view_only {
                    return None;
                }

                let (nx, ny) = self.map_cursor_to_normalized(bounds, cursor)?;
                Some(
                    Action::publish(Message::SessionInput(
                        self.window_id,
                        InputEvent::MouseMove {
                            display_id: self.display_id,
                            nx,
                            ny,
                        },
                    ))
                    .and_capture(),
                )
            }
            mouse::Event::ButtonPressed(mouse::Button::Middle)
                if self.scale_mode == ViewScaleMode::Original =>
            {
                if let Some(pos) = cursor.position_in(bounds) {
                    state.panning_origin = Some((pos, self.pan));
                    return Some(Action::capture());
                }
                None
            }
            mouse::Event::ButtonReleased(mouse::Button::Middle)
                if state.panning_origin.is_some() =>
            {
                state.panning_origin = None;
                Some(Action::capture())
            }
            mouse::Event::ButtonPressed(btn) => {
                if self.annotation_mode {
                    if *btn == mouse::Button::Left
                        && let Some((nx, ny)) = self.map_cursor_to_normalized(bounds, cursor)
                    {
                        state.annotating = true;
                        state.last_annot_emit = Some(Instant::now());
                        return Some(
                            Action::publish(Message::SessionAnnotationStart {
                                window_id: self.window_id,
                                display_id: self.display_id,
                                point: NormalizedPoint::new(nx, ny),
                            })
                            .and_capture(),
                        );
                    }
                    return None;
                }
                if self.chat_focused && cursor.is_over(bounds) {
                    return Some(
                        Action::publish(Message::SessionBlurChat(self.window_id)).and_capture(),
                    );
                }
                if self.view_only {
                    return None;
                }
                let (nx, ny) = self.map_cursor_to_normalized(bounds, cursor)?;
                let button = map_mouse_button(*btn)?;
                if self.side_button_mode == SideButtonMode::NavigateShortcut
                    && let Some(dir) = side_button_to_nav(button)
                {
                    return Some(
                        Action::publish(Message::SessionInput(
                            self.window_id,
                            InputEvent::NavigateGesture {
                                display_id: self.display_id,
                                nx,
                                ny,
                                direction: dir,
                            },
                        ))
                        .and_capture(),
                    );
                }
                Some(
                    Action::publish(Message::SessionInput(
                        self.window_id,
                        InputEvent::MouseButton {
                            display_id: self.display_id,
                            nx,
                            ny,
                            button,
                            pressed: true,
                        },
                    ))
                    .and_capture(),
                )
            }
            mouse::Event::ButtonReleased(btn) => {
                if state.annotating && *btn == mouse::Button::Left {
                    state.annotating = false;
                    state.last_annot_emit = None;
                    let pt = self
                        .map_cursor_to_normalized(bounds, cursor)
                        .map(|(nx, ny)| NormalizedPoint::new(nx, ny));
                    return Some(
                        Action::publish(Message::SessionAnnotationEnd {
                            window_id: self.window_id,
                            point: pt,
                        })
                        .and_capture(),
                    );
                }
                if self.annotation_mode || self.view_only {
                    return None;
                }
                let (nx, ny) = self.map_cursor_to_normalized(bounds, cursor)?;
                let button = map_mouse_button(*btn)?;
                if self.side_button_mode == SideButtonMode::NavigateShortcut
                    && side_button_to_nav(button).is_some()
                {
                    return Some(Action::capture());
                }
                Some(
                    Action::publish(Message::SessionInput(
                        self.window_id,
                        InputEvent::MouseButton {
                            display_id: self.display_id,
                            nx,
                            ny,
                            button,
                            pressed: false,
                        },
                    ))
                    .and_capture(),
                )
            }
            mouse::Event::WheelScrolled { delta } => {
                if self.annotation_mode || self.view_only || !cursor.is_over(bounds) {
                    return None;
                }
                // When the platform-native macOS/Windows hook is active, it captures full-fidelity
                // smooth/inertial scroll directly from NSEvent / Win32 and consumes the OS event.
                if self.native_canvas_slot.lock().native_hook_attached {
                    return Some(Action::capture());
                }
                let (nx, ny) = self
                    .map_cursor_to_normalized(bounds, cursor)
                    .unwrap_or((0.5, 0.5));
                let sf = self.scale_factor.max(0.5);
                // Protocol sign convention: +dy scrolls up, +dx scrolls right.
                // winit horizontal delta is positive when content moves right (= scroll left), so negate X.
                let (dx, dy, unit) = match delta {
                    ScrollDelta::Lines { x, y } => (-*x, *y, ScrollUnit::Line),
                    ScrollDelta::Pixels { x, y } => (-*x / sf, *y / sf, ScrollUnit::Pixel),
                };
                Some(
                    Action::publish(Message::SessionInput(
                        self.window_id,
                        InputEvent::SmoothScroll {
                            display_id: self.display_id,
                            nx,
                            ny,
                            dx,
                            dy,
                            unit,
                            phase: GesturePhase::None,
                            momentum_phase: GesturePhase::None,
                        },
                    ))
                    .and_capture(),
                )
            }
            _ => None,
        }
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> mouse::Interaction {
        if state.panning_origin.is_some() {
            return mouse::Interaction::Grabbing;
        }
        // Host streams cursor-free video frames and sends real-time CursorUpdate events;
        // render one zero-latency local OS cursor shaped to match the remote host pointer.
        if self.cursor_over_video_quad(bounds, cursor) {
            if self.annotation_mode {
                mouse::Interaction::Crosshair
            } else if self.view_only {
                mouse::Interaction::Idle
            } else {
                cursor_shape_to_interaction(self.remote_cursor.0, self.remote_cursor.1)
            }
        } else {
            mouse::Interaction::default()
        }
    }
}

pub fn cursor_shape_to_interaction(visible: bool, shape: CursorShape) -> mouse::Interaction {
    if !visible {
        return mouse::Interaction::Hidden;
    }
    match shape {
        CursorShape::Arrow => mouse::Interaction::Idle,
        CursorShape::IBeam => mouse::Interaction::Text,
        CursorShape::Pointer => mouse::Interaction::Pointer,
        CursorShape::Crosshair => mouse::Interaction::Crosshair,
        CursorShape::ResizeEw => mouse::Interaction::ResizingHorizontally,
        CursorShape::ResizeNs => mouse::Interaction::ResizingVertically,
        CursorShape::ResizeNwSe => mouse::Interaction::ResizingDiagonallyDown,
        CursorShape::ResizeNeSw => mouse::Interaction::ResizingDiagonallyUp,
        CursorShape::Grab => mouse::Interaction::Grab,
        CursorShape::Grabbing => mouse::Interaction::Grabbing,
        CursorShape::Hidden => mouse::Interaction::Hidden,
    }
}

fn map_mouse_button(btn: mouse::Button) -> Option<MouseButton> {
    match btn {
        mouse::Button::Left => Some(MouseButton::Left),
        mouse::Button::Right => Some(MouseButton::Right),
        mouse::Button::Middle => Some(MouseButton::Middle),
        mouse::Button::Back => Some(MouseButton::Back),
        mouse::Button::Forward => Some(MouseButton::Forward),
        mouse::Button::Other(3) => Some(MouseButton::Back),
        mouse::Button::Other(4) => Some(MouseButton::Forward),
        mouse::Button::Other(_) => None,
    }
}

fn side_button_to_nav(btn: MouseButton) -> Option<NavigationGesture> {
    match btn {
        MouseButton::Back => Some(NavigationGesture::Back),
        MouseButton::Forward => Some(NavigationGesture::Forward),
        _ => None,
    }
}
