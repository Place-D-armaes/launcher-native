//! Reserve trailing scroll space without stretching any stage row.
use iced::advanced::{
    layout, mouse, overlay, renderer,
    widget::{tree, Operation, Tree},
    Clipboard, Layout, Shell, Widget,
};
use iced::{Event, Length, Rectangle, Size, Vector};
use iced_luminate::{Element, Renderer, Theme};

pub(super) fn view<'a, M: 'a>(
    content: Element<'a, M>,
    target: Option<iced::widget::Id>,
    height: f32,
    margin: f32,
) -> Element<'a, M> {
    Element::new(FollowContent {
        content,
        target,
        height,
        margin,
    })
}

struct FollowContent<'a, M> {
    content: Element<'a, M>,
    target: Option<iced::widget::Id>,
    height: f32,
    margin: f32,
}

#[derive(Default)]
struct State {
    target: Option<Rectangle>,
    target_id: Option<iced::widget::Id>,
    align_top: bool,
}

#[derive(Default)]
struct FindTarget<'a> {
    id: Option<&'a iced::widget::Id>,
    bounds: Option<Rectangle>,
}

impl Operation for FindTarget<'_> {
    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
        visit(self);
    }

    fn container(&mut self, id: Option<&iced::widget::Id>, bounds: Rectangle) {
        if self.id.is_some() && id == self.id {
            self.bounds = Some(bounds);
        }
    }
}

pub(super) fn anchor_id(target: &iced::widget::Id) -> iced::widget::Id {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    target.hash(&mut hash);
    iced::widget::Id::from(format!("progress-follow-top-{}", hash.finish()))
}

impl<M> Widget<M, Theme, Renderer> for FollowContent<'_, M> {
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
        let state = tree.state.downcast_mut::<State>();
        if state.target_id != self.target {
            state.target_id.clone_from(&self.target);
            state.align_top = false;
        }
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
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let child = self
            .content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits);
        let mut find = FindTarget {
            id: self.target.as_ref(),
            bounds: None,
        };
        if self.target.is_some() {
            self.content.as_widget_mut().operate(
                &mut tree.children[0],
                Layout::new(&child),
                renderer,
                &mut find,
            );
        }
        tree.state.downcast_mut::<State>().target = find.bounds;
        let size = child.size();
        let height = find.bounds.map_or(size.height, |bounds| {
            size.height.max(bounds.y + self.height)
        });
        layout::Node::with_children(Size::new(size.width, height), vec![child])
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
        let state = tree.state.downcast_mut::<State>();
        if let Some(bounds) = state.target {
            let visible_top = viewport.y - layout.bounds().y;
            let margin = self.margin.min(viewport.height / 4.0);
            if bounds.y < visible_top + margin - 0.5
                || bounds.y + bounds.height > visible_top + viewport.height - margin + 0.5
            {
                state.align_top = true;
            }
        }
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout.children().next().unwrap(),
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
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout.children().next().unwrap(),
            cursor,
            viewport,
        );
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
        if let (Some(bounds), Some(target)) = (
            tree.state.downcast_ref::<State>().target,
            self.target.as_ref(),
        ) {
            operation.container(
                Some(&anchor_id(target)),
                Rectangle {
                    x: layout.bounds().x + bounds.x,
                    y: layout.bounds().y + bounds.y,
                    width: bounds.width,
                    height: if tree.state.downcast_ref::<State>().align_top {
                        self.height
                    } else {
                        bounds.height
                    },
                },
            );
        }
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
