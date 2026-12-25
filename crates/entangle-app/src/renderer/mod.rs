pub mod pipeline;

use std::sync::Arc;

use entangle_media::DecodedFrame;
use entangle_proto::{InputEvent, MouseButton};
use iced::mouse::{self, Cursor, ScrollDelta};
use iced::widget::shader::{self, Action};
use iced::{Event, Rectangle, window};

use crate::message::Message;
use crate::renderer::pipeline::{VideoFramePrimitive, compute_fit_scales};

/// Interactive GPU video canvas widget capturing pointer events directly in aspect-fitted space.
pub struct VideoCanvasProgram {
    pub window_id: window::Id,
    pub session_key: u64,
    pub display_id: u32,
    pub frame: Option<Arc<DecodedFrame>>,
    pub stretch_fill: bool,
}

impl VideoCanvasProgram {
    fn map_cursor_to_normalized(
        &self,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<(f32, f32)> {
        let pos = cursor.position_in(bounds)?;
        let (vw, vh) = self
            .frame
            .as_ref()
            .map(|f| (f.width as f32, f.height as f32))
            .unwrap_or((bounds.width, bounds.height));

        let (sx, sy) = if self.stretch_fill {
            (1.0, 1.0)
        } else {
            compute_fit_scales(bounds.width, bounds.height, vw, vh)
        };

        let video_w = bounds.width * sx;
        let video_h = bounds.height * sy;
        let pad_x = (bounds.width - video_w) * 0.5;
        let pad_y = (bounds.height - video_h) * 0.5;

        if video_w <= 1.0 || video_h <= 1.0 {
            return None;
        }
        let nx = ((pos.x - pad_x) / video_w).clamp(0.0, 1.0);
        let ny = ((pos.y - pad_y) / video_h).clamp(0.0, 1.0);
        Some((nx, ny))
    }
}

impl shader::Program<Message> for VideoCanvasProgram {
    type State = ();
    type Primitive = VideoFramePrimitive;

    fn draw(
        &self,
        _state: &Self::State,
        _cursor: Cursor,
        _bounds: Rectangle,
    ) -> Self::Primitive {
        VideoFramePrimitive {
            session_key: self.session_key,
            frame: self.frame.clone(),
            stretch_fill: self.stretch_fill,
        }
    }

    fn update(
        &self,
        _state: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<Message>> {
        let Event::Mouse(mouse_event) = event else {
            return None;
        };

        match mouse_event {
            mouse::Event::CursorMoved { .. } => {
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
            mouse::Event::ButtonPressed(btn) => {
                let (nx, ny) = self.map_cursor_to_normalized(bounds, cursor)?;
                let button = map_mouse_button(*btn)?;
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
                let (nx, ny) = self.map_cursor_to_normalized(bounds, cursor)?;
                let button = map_mouse_button(*btn)?;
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
                if !cursor.is_over(bounds) {
                    return None;
                }
                let (dx, dy) = match delta {
                    ScrollDelta::Lines { x, y } => (*x * 3.0, *y * 3.0),
                    ScrollDelta::Pixels { x, y } => (*x / 18.0, *y / 18.0),
                };
                Some(
                    Action::publish(Message::SessionInput(
                        self.window_id,
                        InputEvent::MouseWheel { dx, dy },
                    ))
                    .and_capture(),
                )
            }
            _ => None,
        }
    }
}

fn map_mouse_button(btn: mouse::Button) -> Option<MouseButton> {
    match btn {
        mouse::Button::Left => Some(MouseButton::Left),
        mouse::Button::Right => Some(MouseButton::Right),
        mouse::Button::Middle => Some(MouseButton::Middle),
        mouse::Button::Back => Some(MouseButton::Back),
        mouse::Button::Forward => Some(MouseButton::Forward),
        mouse::Button::Other(_) => None,
    }
}
