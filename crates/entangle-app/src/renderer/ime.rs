//! Thin Iced custom widget wrapper enabling OS-native IME composition (`InputMethod::Enabled`)
//! over the remote desktop video canvas without disrupting mouse/shader interaction.

use iced::advanced::layout::{self, Layout};
use iced::advanced::overlay;
use iced::advanced::renderer;
use iced::advanced::widget::{Operation, Tree, Widget, tree};
use iced::advanced::{Clipboard, Shell};
use iced::advanced::input_method::{self, InputMethod, Purpose};
use iced::{Element, Event, Length, Point, Rectangle, Size, Theme, Vector, mouse, window};

use crate::message::Message;

#[derive(Default)]
struct ImeCanvasState {
    last_cursor: Option<Point>,
}

pub struct ImeCanvas<'a> {
    window_id: window::Id,
    ime_enabled: bool,
    content: Element<'a, Message>,
}

impl<'a> ImeCanvas<'a> {
    pub fn new(
        window_id: window::Id,
        ime_enabled: bool,
        content: impl Into<Element<'a, Message>>,
    ) -> Self {
        Self {
            window_id,
            ime_enabled,
            content: content.into(),
        }
    }
}

impl<'a> Widget<Message, Theme, iced::Renderer> for ImeCanvas<'a> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<ImeCanvasState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(ImeCanvasState::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<ImeCanvasState>();
        if let Some(pos) = cursor.position() {
            state.last_cursor = Some(pos);
        }

        let bounds = layout.bounds();
        if self.ime_enabled {
            let anchor = state
                .last_cursor
                .filter(|p| bounds.contains(*p))
                .unwrap_or_else(|| Point::new(bounds.x + 24.0, bounds.y + bounds.height - 32.0));
            let cursor_rect = Rectangle {
                x: anchor.x,
                y: anchor.y,
                width: 2.0,
                height: 22.0,
            };
            shell.request_input_method::<&str>(&InputMethod::Enabled {
                cursor: cursor_rect,
                purpose: Purpose::Normal,
                preedit: None,
            });
        } else {
            shell.request_input_method::<&str>(&InputMethod::Disabled);
        }

        if self.ime_enabled
            && let Event::InputMethod(ime_event) = event
        {
            match ime_event {
                input_method::Event::Preedit(text, _) => {
                    shell.publish(Message::SessionImePreedit(self.window_id, text.clone()));
                    shell.capture_event();
                    return;
                }
                input_method::Event::Commit(text) => {
                    shell.publish(Message::SessionImeCommit(self.window_id, text.clone()));
                    shell.capture_event();
                    return;
                }
                input_method::Event::Closed => {
                    shell.publish(Message::SessionImeClosed(self.window_id));
                    shell.capture_event();
                    return;
                }
                input_method::Event::Opened => {}
            }
        }

        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a> From<ImeCanvas<'a>> for Element<'a, Message> {
    fn from(canvas: ImeCanvas<'a>) -> Self {
        Element::new(canvas)
    }
}
