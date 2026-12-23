//! Reset widget state when a new operation replaces the displayed stage list.
use std::hash::{DefaultHasher, Hash, Hasher};

use iced::{
    widget::{container, keyed, Id},
    Length, Padding,
};
use iced_luminate::{widget::fading_scrollable::fading_scrollable, Element, Luminate};
use iced_texture_cache::TextureCacheId;

pub(super) fn view<'a, M: 'a>(
    content: Element<'a, M>,
    height: f32,
    follow_margin: f32,
    identity: Option<(Id, TextureCacheId)>,
    target: Option<Id>,
    align_top: bool,
    kit: &'a Luminate,
) -> Element<'a, M> {
    let mut key = DefaultHasher::new();
    identity.hash(&mut key);
    let content = if align_top {
        super::follow_content::view(content, target.clone(), height, follow_margin)
    } else {
        content
    };
    let target = if align_top {
        target.as_ref().map(super::follow_content::anchor_id)
    } else {
        target
    };
    let scrollable = fading_scrollable(container(content).padding(Padding::ZERO))
        .motion(kit.motion().clone())
        .width(Length::Fill)
        .height(height)
        .pill(3, 3)
        .gutter(8)
        .subpixel_scroll(true)
        .follow(target)
        .follow_margin(follow_margin);
    // Keyed child replacement resets offsets, manual-follow suspension and
    // animation state without duplicating FadingScrollable's widget lifecycle.
    keyed::Column::with_children([(key.finish(), scrollable.into())])
        .width(Length::Fill)
        .into()
}
