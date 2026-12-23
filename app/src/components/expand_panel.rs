use iced::advanced::{
    layout::{Layout, Limits, Node},
    mouse, overlay,
    renderer::{self, Renderer as _},
    widget::{tree, Operation, Tree},
    Clipboard, Shell, Widget,
};
use iced::{window, Event, Length, Point, Rectangle, Size, Vector};
use iced_luminate::animate::{snap_between, Anim, DeviceGrid, Tier};
use iced_luminate::{Element, Renderer, Theme};

pub fn expand_panel<'a, M: 'a>(
    content: impl Into<Element<'a, M>>,
    rest_height: f32,
    expand: Anim<f32>,
) -> Element<'a, M> {
    Element::new(ExpandPanel {
        content: content.into(),
        rest_height,
        expand,
    })
}

struct ExpandPanel<'a, M> {
    content: Element<'a, M>,
    rest_height: f32,
    expand: Anim<f32>,
}

#[derive(Default)]
struct State {
    rest: Option<f32>,
    was_animating: bool,
}

impl<M> Widget<M, Theme, Renderer> for ExpandPanel<'_, M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn size_hint(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &Limits) -> Node {
        self.expand.mark_tier(Tier::Layout);
        let state = tree.state.downcast_mut::<State>();

        let max = limits.max();
        let max_height = if max.height.is_finite() {
            max.height
        } else {
            self.rest_height
        };
        let rest_height = self.rest_height.min(max_height).max(0.0);
        let factor = self.expand.get();
        let factor = if factor.is_finite() {
            factor.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let raw_height = rest_height + (max_height - rest_height) * factor;

        let height = if self.expand.is_animating() {
            let scale = renderer
                .device_scale()
                .filter(|s| s.is_finite() && *s > 0.0)
                .unwrap_or(1.0);
            let target_factor = self.expand.target().clamp(0.0, 1.0);
            let target_height = rest_height + (max_height - rest_height) * target_factor;
            let from = state.rest.unwrap_or(f32::NAN);
            snap_between(raw_height, from, target_height, scale).max(0.0)
        } else {
            state.rest = Some(raw_height);
            raw_height
        };

        let child_limits = Limits::new(
            Size::new(limits.min().width, height),
            Size::new(max.width, height),
        );
        let child =
            self.content
                .as_widget_mut()
                .layout(&mut tree.children[0], renderer, &child_limits);
        let size = Size::new(child.size().width.max(limits.min().width), height);

        Node::with_children(size, vec![child.move_to(Point::ORIGIN)])
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        if matches!(event, Event::Window(window::Event::RedrawRequested(_))) {
            let state = tree.state.downcast_mut::<State>();
            let animating = self.expand.is_animating();
            if animating || state.was_animating {
                shell.invalidate_layout();
                shell.request_redraw();
            }
            state.was_animating = animating;
        }
        let child_layout = layout.children().next().unwrap();
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            child_layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let Some(visible) = layout.bounds().intersection(viewport) else {
            return;
        };
        let child_layout = layout.children().next().unwrap();
        renderer.with_layer(visible, |renderer| {
            self.content.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                style,
                child_layout,
                cursor,
                &visible,
            );
        });
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout.children().next().unwrap(),
            cursor,
            viewport,
            renderer,
        )
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content.as_widget_mut().operate(
            &mut tree.children[0],
            layout.children().next().unwrap(),
            renderer,
            operation,
        );
    }

    fn overlay<'a>(
        &'a mut self,
        tree: &'a mut Tree,
        layout: Layout<'a>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'a, M, Theme, Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout.children().next().unwrap(),
            renderer,
            viewport,
            translation,
        )
    }
}
