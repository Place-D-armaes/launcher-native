use iced::advanced::image::{self, Image, Renderer as _};
use iced::advanced::layout::{Layout, Limits, Node};
use iced::advanced::renderer;
use iced::advanced::widget::{tree, Operation, Tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::alignment::{Horizontal, Vertical};
use iced::widget::image::Handle;
use iced::{border, ContentFit, Length, Point, Radians, Rectangle, Size};
use iced_luminate::{Element, Renderer, Theme};

pub fn cover_image(handle: Handle) -> CoverImage {
    CoverImage {
        handle,
        width: Length::Fill,
        height: Length::Fill,
        horizontal_alignment: Horizontal::Center,
        vertical_alignment: Vertical::Center,
        scale: 1.0,
        opacity: 1.0,
        border_radius: border::Radius::default(),
    }
}

pub struct CoverImage {
    handle: Handle,
    width: Length,
    height: Length,
    horizontal_alignment: Horizontal,
    vertical_alignment: Vertical,
    scale: f32,
    opacity: f32,
    border_radius: border::Radius,
}

impl CoverImage {
    pub fn align(mut self, horizontal: Horizontal, vertical: Vertical) -> Self {
        self.horizontal_alignment = horizontal;
        self.vertical_alignment = vertical;
        self
    }

    pub fn scale(mut self, scale: f32) -> Self {
        self.scale = scale;
        self
    }
}

impl<M> Widget<M, Theme, Renderer> for CoverImage {
    fn tag(&self) -> tree::Tag {
        tree::Tag::stateless()
    }

    fn state(&self) -> tree::State {
        tree::State::None
    }

    fn size(&self) -> Size<Length> {
        Size::new(self.width, self.height)
    }

    fn layout(&mut self, _tree: &mut Tree, renderer: &Renderer, limits: &Limits) -> Node {
        let image_size = renderer
            .measure_image(&self.handle)
            .map(|size| Size::new(size.width as f32, size.height as f32))
            .unwrap_or(Size::ZERO);

        Node::new(limits.resolve(self.width, self.height, image_size))
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: iced::mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(clip_bounds) = bounds.intersection(viewport) else {
            return;
        };

        let Some(raw_size) = renderer.measure_image(&self.handle) else {
            return;
        };
        if raw_size.width == 0 || raw_size.height == 0 {
            return;
        }

        let image_size = Size::new(raw_size.width as f32, raw_size.height as f32);
        let fitted = ContentFit::Cover.fit(image_size, bounds.size());
        let scale = if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        };
        let draw_size = Size::new(fitted.width * scale, fitted.height * scale);

        let x = match self.horizontal_alignment {
            Horizontal::Left => bounds.x,
            Horizontal::Center => bounds.center_x() - draw_size.width / 2.0,
            Horizontal::Right => bounds.x + bounds.width - draw_size.width,
        };
        let y = match self.vertical_alignment {
            Vertical::Top => bounds.y,
            Vertical::Center => bounds.center_y() - draw_size.height / 2.0,
            Vertical::Bottom => bounds.y + bounds.height - draw_size.height,
        };

        renderer.draw_image(
            Image {
                handle: self.handle.clone(),
                border_radius: self.border_radius,
                filter_method: image::FilterMethod::Linear,
                rotation: Radians(0.0),
                opacity: self.opacity,
                snap: true,
            },
            Rectangle::new(Point::new(x, y), draw_size),
            clip_bounds,
        );
    }

    fn operate(
        &mut self,
        _tree: &mut Tree,
        _layout: Layout<'_>,
        _renderer: &Renderer,
        _operation: &mut dyn Operation,
    ) {
    }

    fn update(
        &mut self,
        _tree: &mut Tree,
        _event: &iced::Event,
        _layout: Layout<'_>,
        _cursor: iced::mouse::Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        _shell: &mut Shell<'_, M>,
        _viewport: &Rectangle,
    ) {
    }
}

impl<'a, M: 'a> From<CoverImage> for Element<'a, M> {
    fn from(widget: CoverImage) -> Self {
        Element::new(widget)
    }
}
