use std::time::Duration;

use iced::Padding;
use iced_luminate::animate::{
    motion_set, Anim, Curve, Motion, MotionKey, Repeat, TimingFunction as Easing,
};
use iced_luminate::theme::typography::TextSize;

const PENDING_STAGGER: Duration = Duration::from_millis(300);
const PENDING_PULSE: Curve = Curve::ease(Easing::EASE_IN_OUT, Duration::from_millis(900))
    .repeat(Repeat::forever().alternate());

pub(super) fn pending_opacity(
    motion: &Motion,
    key: MotionKey,
    index: usize,
    pending: bool,
) -> Anim<f32> {
    if !pending {
        return motion.to(key, Curve::ease(Easing::Linear, Duration::ZERO), 1.0);
    }

    // `play` restarts on every call. Reuse the live track across view rebuilds
    // so progress messages cannot reset the pulse or its initial delay.
    motion
        .get::<f32>(key)
        .filter(Anim::is_animating)
        .unwrap_or_else(|| {
            motion.play(
                key,
                PENDING_PULSE.delayed(PENDING_STAGGER.mul_f64(index as f64)),
                1.0,
                0.3,
            )
        })
}

motion_set! {
    pub struct ItemStyle -> ItemStyleAnim {
        pub padding: Padding
    }
}

pub const ITEM_INACTIVE: ItemStyle = ItemStyle {
    padding: Padding {
        top: 0.0,
        bottom: 0.0,
        left: 0.0,
        right: 0.0,
    },
};

pub const ITEM_ACTIVE: ItemStyle = ItemStyle {
    padding: Padding {
        top: 10.0,
        bottom: 10.0 + BAR_HEIGHT,
        left: 0.0,
        right: 0.0,
    },
};

motion_set! {
    pub struct IconStyle -> IconStyleAnim {
        pub icon_physical_size: f32,
        pub icon_scale: f32,
        pub icon_opacity: f32,
    }
}

pub const ICON_SIZE: f32 = 20.0;
pub const ICON_GAP: f32 = 7.0;

pub const ICON_HIDDEN: IconStyle = IconStyle {
    icon_physical_size: 0.0,
    icon_scale: 2.0,
    icon_opacity: 0.0,
};

pub const ICON_SHOWN: IconStyle = IconStyle {
    icon_physical_size: ICON_SIZE + ICON_GAP,
    icon_scale: 1.0,
    icon_opacity: 1.0,
};

motion_set! {
    pub struct LabelStyle -> LabelStyleAnim {
        pub size: f32,
        pub weight: f32
    }
}

pub const LABEL_ACTIVE_SIZE: TextSize = TextSize::Xl;
pub const LABEL_SWAP_CURVE: Curve = Curve::ease(Easing::Linear, Duration::from_millis(500));

pub const LABEL_INACTIVE: LabelStyle = LabelStyle {
    size: TextSize::Md.metrics().size,
    weight: 400.0,
};
pub const LABEL_ACTIVE: LabelStyle = LabelStyle {
    size: LABEL_ACTIVE_SIZE.metrics().size,
    weight: 500.0,
};

motion_set! {
    pub struct BarStyle -> BarStyleAnim {
        pub opacity: f32,
        pub offset_y: f32,
        pub padding: Padding,
    }
}

pub const BAR_HEIGHT: f32 = 6.0;

pub const BAR_INACTIVE: BarStyle = BarStyle {
    opacity: 0.0,
    offset_y: -BAR_HEIGHT,
    padding: Padding {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    },
};

pub const BAR_ACTIVE: BarStyle = BarStyle {
    opacity: 1.0,
    offset_y: 0.0,
    padding: Padding {
        top: BAR_HEIGHT,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    },
};

#[cfg(test)]
mod tests {
    use super::*;
    use iced_luminate::animate::key;
    use std::time::Instant;

    fn advance(motion: &Motion, now: &mut Instant, millis: u64) {
        // Match real redraws: Motion caps large frame deltas after stalls.
        for _ in 0..millis / 10 {
            *now += Duration::from_millis(10);
            let _ = motion.tick(*now);
        }
    }

    #[test]
    fn pending_pulses_stagger_repeat_and_survive_view_rebuilds() {
        let motion = Motion::new();
        let keys = [key!(), key!(), key!()];
        let values: [_; 3] =
            std::array::from_fn(|index| pending_opacity(&motion, keys[index], index, true));
        let mut now = Instant::now();
        let _ = motion.tick(now);
        assert!(values.iter().all(|value| value.get() == 1.0));

        advance(&motion, &mut now, 300);
        assert!(values[0].get() < 1.0);
        assert_eq!(values[1].get(), 1.0);
        assert_eq!(values[2].get(), 1.0);

        advance(&motion, &mut now, 600);
        assert!((values[0].get() - 0.3).abs() < 0.001);
        assert!(values[0].get() < values[1].get());
        assert!(values[1].get() < values[2].get());
        for (index, key) in keys.into_iter().enumerate() {
            let before = values[index].get();
            let rebuilt = pending_opacity(&motion, key, index, true);
            assert_eq!(rebuilt.get(), before, "rebuild must preserve the phase");
        }

        advance(&motion, &mut now, 900);
        assert!((values[0].get() - 1.0).abs() < 0.001);
        advance(&motion, &mut now, 900);
        assert!((values[0].get() - 0.3).abs() < 0.001);
        assert!(values.iter().all(Anim::is_animating));
    }

    #[test]
    fn leaving_pending_stops_the_pulse_and_restores_opacity() {
        let motion = Motion::new();
        let key = key!();
        let opacity = pending_opacity(&motion, key, 0, true);
        let mut now = Instant::now();
        let _ = motion.tick(now);
        advance(&motion, &mut now, 900);
        assert!((opacity.get() - 0.3).abs() < 0.001);

        let opacity = pending_opacity(&motion, key, 0, false);
        advance(&motion, &mut now, 20);
        assert_eq!(opacity.get(), 1.0);
        assert!(!opacity.is_animating());
    }
}
