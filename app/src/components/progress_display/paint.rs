//! Group opacity for stage details through the public texture API.
use iced::advanced::Renderer as _;
use iced::{Rectangle, Size, Vector};
use iced_luminate::Renderer;
use iced_texture_cache::{Composite, Record, TextureCache, TextureRenderer};

/// Record the clipped detail box and composite it with group opacity.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    renderer: &mut Renderer,
    cache: &TextureCache,
    bounds: Rectangle,
    viewport: &Rectangle,
    opacity: f32,
    mut content: impl FnMut(&mut Renderer),
) {
    let Some(visible) = bounds.intersection(viewport) else {
        return;
    };
    if opacity <= 0.0 || bounds.width <= 0.0 || bounds.height <= 0.0 {
        return;
    }
    if opacity >= 1.0 {
        renderer.with_layer(visible, content);
        return;
    }

    let scale = renderer.scale_factor();
    let x = (bounds.x * scale).floor();
    let y = (bounds.y * scale).floor();
    let width = (bounds.width * scale + bounds.x * scale).ceil() - x;
    let height = (bounds.height * scale + bounds.y * scale).ceil() - y;
    let recorded = Rectangle::new(
        iced::Point::new(x / scale, y / scale),
        Size::new(width / scale, height / scale),
    );
    let result = renderer.record(
        cache,
        Size::new(width as u32, height as u32),
        scale,
        |renderer| {
            renderer.with_translation(Vector::new(-recorded.x, -recorded.y), |renderer| {
                renderer.with_layer(visible, &mut content)
            })
        },
    );
    // Preserve content if an unusually large viewport exceeds texture limits.
    // Group alpha cannot be applied without the intermediate texture.
    if matches!(result, Record::Uncacheable) {
        renderer.with_layer(visible, content);
        return;
    }

    let filter = renderer.filter_quality();
    renderer.draw_cached(
        cache,
        recorded,
        recorded,
        visible,
        Composite::new(filter).opacity(opacity),
    );
}
