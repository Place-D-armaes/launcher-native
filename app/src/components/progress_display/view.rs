use std::{
    hash::{DefaultHasher, Hash, Hasher},
    time::{Duration, Instant},
};

use iced::{
    border::Radius,
    font::Weight,
    widget::{column, container, row, stack, svg, Column, Id, Space},
    Alignment, Border, Length, Padding,
};
use iced_luminate::animate::{
    curves::{BOUNCY, QUICK},
    key,
    widget::sized,
    Curve, SpringParams,
};
use iced_luminate::{
    theme::typography::{TextSize, TextStyle},
    widget::animated_text::{animated_text, SizeLayout},
    Element, Luminate,
};
use iced_texture_cache::{layer, PixelSnap};
use sonata_launcher_core::operations::message::stage::OperationStage;

use crate::{
    assets::icons::CHECK_CIRCLE,
    components::progress_display::{
        animate::{
            pending_opacity, BAR_ACTIVE, BAR_INACTIVE, ICON_HIDDEN, ICON_SHOWN, ITEM_ACTIVE,
            ITEM_INACTIVE, LABEL_ACTIVE, LABEL_ACTIVE_SIZE, LABEL_INACTIVE, LABEL_SWAP_CURVE,
        },
        Stage, StageState,
    },
};

/// How long a stage has to stay `Running` before it is drawn as active.
///
/// A stage whose work is already done on disk still goes through the whole
/// cycle in the core — `Started`, one `Progress` with `N/N`, `Completed` —
/// only a few milliseconds apart. Drawn as it arrives, that is a bar that
/// starts sliding in and immediately slides back out. Below this threshold
/// the stage goes straight from pending to done.
///
/// Has to be checked on a later frame than the one that saw the stage start,
/// so the caller must keep redrawing while something runs (`ticks`).
const ACTIVE_DELAY: Duration = Duration::from_millis(150);

const ALT_LABEL_DELAY: Duration = Duration::from_secs(10);
const ALT_LABEL_SHOWN: Duration = Duration::from_secs(5);
const ALT_LABEL_HIDDEN: Duration = Duration::from_secs(5);

pub struct ProgressDisplay<'s> {
    stages: &'s [Stage],
    now: Instant,
    height: Option<f32>,
    padding: Padding,
    follow_margin: f32,
    id: Id,
}

#[allow(dead_code)]
impl<'s> ProgressDisplay<'s> {
    #[must_use]
    pub fn new(stages: &'s [Stage]) -> Self {
        Self {
            stages,
            now: Instant::now(),
            height: None,
            // The completion icon is scaled to 2x while entering and leaving.
            // Leave room for its overshoot at every edge of the scroll content.
            padding: Padding::from(12.0),
            follow_margin: 12.0,
            id: Id::new("progress-display"),
        }
    }

    /// Use distinct stable IDs when presenting the same stages more than once
    /// under a shared Luminate, so their content animations stay independent.
    #[must_use]
    pub fn id(mut self, id: impl Into<Id>) -> Self {
        self.id = id.into();
        self
    }

    /// Fixes the viewport height and smoothly follows the presented running stage.
    #[must_use]
    pub fn height(mut self, height: f32) -> Self {
        self.height = Some(if height.is_finite() {
            height.max(0.0)
        } else {
            0.0
        });
        self
    }

    /// Sets the inset around the stage list, including animated icon overshoot.
    /// Defaults to 12 logical pixels; use `Padding::ZERO` to remove it.
    #[must_use]
    pub fn padding(mut self, padding: Padding) -> Self {
        self.padding = padding;
        self
    }

    /// Sets the gap between the followed stage and the viewport edge.
    #[must_use]
    pub fn follow_margin(mut self, margin: f32) -> Self {
        self.follow_margin = if margin.is_finite() {
            margin.max(0.0)
        } else {
            0.0
        };
        self
    }

    /// Supply content for every relevant stage on every view, including inactive
    /// ones, so the previous stage can animate closed when the next one starts.
    #[must_use]
    pub fn stage_content<'a, Message: 'a>(
        self,
        stage: OperationStage,
        content: impl Into<Element<'a, Message>>,
    ) -> ProgressDisplayWithContent<'s, 'a, Message> {
        ProgressDisplayWithContent {
            display: self,
            contents: vec![(stage, content.into())],
        }
    }

    #[must_use]
    pub fn view<'a, Message: 'a>(self, kit: &'a Luminate) -> Element<'a, Message> {
        self.build(kit, Vec::new())
    }

    fn build<'a, Message: 'a>(
        self,
        kit: &'a Luminate,
        mut contents: Vec<(OperationStage, Element<'a, Message>)>,
    ) -> Element<'a, Message> {
        let identity = self
            .stages
            .first()
            .map(|stage| (self.id.clone(), stage.icon_texture.id()));
        let active = self
            .stages
            .iter()
            .find(|stage| {
                matches!(
                    presented(&stage.state, self.now),
                    StageState::Running { .. }
                )
            })
            // Keep a real row as the target after Running disappears. In a
            // short viewport the glide and row collapse may still be underway,
            // and the last stage may have completed before it was presented.
            .or_else(|| {
                self.stages.iter().rev().find(|stage| {
                    matches!(
                        stage.state,
                        StageState::Done(_)
                            | StageState::DoneUnknown
                            | StageState::Skipped(_)
                            | StageState::Failed
                            | StageState::Cancelled
                    )
                })
            })
            .map(|stage| stage_id(stage, &self.id));
        let rows = self.stages.iter().enumerate().map(|(index, stage)| {
            let content = contents
                .iter()
                .position(|(kind, _)| *kind == stage.kind)
                .map(|index| contents.remove(index).1);
            container(stage_row(kit, stage, index, self.now, content, &self.id))
                .width(Length::Fill)
                .into()
        });
        let content = container(Column::with_children(rows).spacing(6).width(Length::Fill))
            .padding(self.padding)
            .width(Length::Fill)
            .into();
        match self.height {
            Some(height) => super::viewport::view(
                content,
                height,
                self.follow_margin,
                identity,
                active,
                self.stages.iter().skip(1).any(|stage| {
                    matches!(
                        presented(&stage.state, self.now),
                        StageState::Running { .. }
                    )
                }),
                kit,
            ),
            None => content,
        }
    }
}

/// Builder carrying arbitrary Iced elements without borrowing the stage model
/// for the lifetime of the returned view (e.g. inside `ops.with(...)`).
#[allow(dead_code)]
pub struct ProgressDisplayWithContent<'s, 'a, Message> {
    display: ProgressDisplay<'s>,
    contents: Vec<(OperationStage, Element<'a, Message>)>,
}

#[allow(dead_code)]
impl<'s, 'a, Message: 'a> ProgressDisplayWithContent<'s, 'a, Message> {
    #[must_use]
    pub fn id(mut self, id: impl Into<Id>) -> Self {
        self.display = self.display.id(id);
        self
    }

    #[must_use]
    pub fn height(mut self, height: f32) -> Self {
        self.display = self.display.height(height);
        self
    }

    /// Sets the inset around the stage list, including animated icon overshoot.
    #[must_use]
    pub fn padding(mut self, padding: Padding) -> Self {
        self.display = self.display.padding(padding);
        self
    }

    /// Sets the gap between the followed stage and the viewport edge.
    #[must_use]
    pub fn follow_margin(mut self, margin: f32) -> Self {
        self.display = self.display.follow_margin(margin);
        self
    }

    #[must_use]
    pub fn stage_content(
        mut self,
        stage: OperationStage,
        content: impl Into<Element<'a, Message>>,
    ) -> Self {
        self.contents.retain(|(kind, _)| *kind != stage);
        self.contents.push((stage, content.into()));
        self
    }

    #[must_use]
    pub fn view(self, kit: &'a Luminate) -> Element<'a, Message> {
        self.display.build(kit, self.contents)
    }
}

fn stage_id(stage: &Stage, scope: &Id) -> Id {
    let mut hasher = DefaultHasher::new();
    (scope, stage.icon_texture.id()).hash(&mut hasher);
    Id::from(format!("progress-{}", hasher.finish()))
}

fn stage_row<'a, Message: 'a>(
    kit: &'a Luminate,
    stage: &Stage,
    index: usize,
    now: Instant,
    details: Option<Element<'a, Message>>,
    scope: &Id,
) -> Element<'a, Message> {
    let palette = &kit.theme().palette;
    let pixel_snap = true;
    let texture_snap = PixelSnap::LayoutOnly;
    let state = presented(&stage.state, now);

    let (size, weight) = match *state {
        StageState::Running { .. } => (TextSize::Lg, Weight::Medium),
        StageState::Done(_) | StageState::DoneUnknown => (TextSize::Md, Weight::Medium),
        StageState::Pending
        | StageState::Skipped(_)
        | StageState::Failed
        | StageState::Cancelled => (TextSize::Md, Weight::Normal),
    };

    let done = matches!(
        state,
        StageState::Done(_) | StageState::DoneUnknown | StageState::Skipped(_)
    );

    let icon_anim = kit.motion().to_set(
        key!(stage.kind as u8).with(&(scope, stage.icon_texture.id())),
        BOUNCY,
        if done { ICON_SHOWN } else { ICON_HIDDEN },
    );
    let icon_activity = icon_anim.clone();

    let icon: Element<'a, Message> = layer(
        svg(CHECK_CIRCLE.clone())
            .width(20.0)
            .height(20.0)
            .style(move |_, _| svg::Style {
                color: Some(palette.text_primary),
            }),
    )
    .cache(stage.icon_texture.clone())
    .pixel_snap(texture_snap)
    .opacity(icon_anim.icon_opacity)
    .scale(icon_anim.icon_scale)
    .into();

    let running = matches!(state, StageState::Running { .. });

    let label_anim = kit.motion().to_set(
        key!(stage.kind as u8).with(&(scope, stage.icon_texture.id())),
        QUICK,
        if running {
            LABEL_ACTIVE
        } else {
            LABEL_INACTIVE
        },
    );

    let label_swap_anim = kit.motion().to(
        key!(stage.kind as u8).with(&(scope, stage.icon_texture.id())),
        LABEL_SWAP_CURVE,
        if show_alt(state, now) { 1.0_f32 } else { 0.0 },
    );
    let label_activity = label_anim.clone();
    let swap_activity = label_swap_anim.clone();

    let alt_text = stage
        .last_progress
        .map(|(current, total)| format!("Downloading • {current}/{total}"))
        .unwrap_or_default();

    let title_opacity = label_swap_anim.map(|t| (1.0 - 2.0 * t).clamp(0.0, 1.0));
    let alt_opacity = label_swap_anim.map(|t| (2.0 * t - 1.0).clamp(0.0, 1.0));

    let title = row![
        sized(Space::new()).width(&icon_anim.icon_physical_size),
        stack![
            animated_text(title(stage.kind, state), TextStyle::text(size, weight),)
                .weight_step(1.0)
                .size(&label_anim.size)
                .weight(&label_anim.weight)
                .color(palette.text_primary)
                .width(Length::Fill)
                .size_layout(SizeLayout::Composited)
                .pixel_snap(pixel_snap)
                .opacity(title_opacity),
            animated_text(alt_text, TextStyle::text(LABEL_ACTIVE_SIZE, Weight::Medium))
                .weight_step(1.0)
                .size(label_anim.size)
                .weight(label_anim.weight)
                .color(palette.text_primary)
                .width(Length::Fill)
                .size_layout(SizeLayout::Composited)
                .pixel_snap(pixel_snap)
                .opacity(alt_opacity)
        ]
    ]
    .width(Length::Fill);

    let label = stack![title, container(icon).center_y(Length::Fill)];

    let (status, color) = match state {
        StageState::Pending => ("Pending".to_string(), palette.text_tertiary),
        StageState::Running {
            since,
            progress: Some((_, _)),
        } => (
            elapsed(now.saturating_duration_since(*since)),
            palette.text_tertiary,
        ),
        StageState::Running {
            since,
            progress: None,
        } => (
            elapsed(now.saturating_duration_since(*since)),
            palette.text_tertiary,
        ),
        StageState::Done(took) => (format!("Done in {}", elapsed(*took)), palette.text_tertiary),
        StageState::DoneUnknown => ("Done (timing unavailable)".into(), palette.text_tertiary),
        StageState::Failed => ("Failed".to_string(), palette.red.s600),
        StageState::Cancelled => ("Cancelled".to_string(), palette.text_tertiary),
        StageState::Skipped(_) => ("Skipped".to_string(), palette.text_tertiary),
    };

    let status_opacity = pending_opacity(
        kit.motion(),
        key!(stage.kind as u8).with(&(scope, stage.icon_texture.id())),
        index,
        matches!(state, StageState::Pending),
    );
    let status_activity = status_opacity.clone();
    let head = row![
        label,
        animated_text(status, TextStyle::text(TextSize::Md, Weight::Normal))
            .color(color)
            .pixel_snap(pixel_snap)
            .opacity(status_opacity)
    ]
    .align_y(Alignment::Center);

    let bar_anim = kit.motion().to_set(
        key!(stage.kind as u8).with(&(scope, stage.icon_texture.id())),
        QUICK,
        if running { BAR_ACTIVE } else { BAR_INACTIVE },
    );

    let bar: Element<'a, Message> = if let StageState::Running {
        progress: Some((current, total)),
        ..
    } = *state
    {
        let ratio = if total == 0 {
            1.0
        } else {
            current as f32 / total as f32
        };

        kit.progress_bar(0.0..=1.0, ratio).smoothed().into()
    } else if let StageState::Running { progress: None, .. } = *state {
        kit.progress_bar(0.0..=1.0, 0.0).indeterminate(true).into()
    } else {
        kit.progress_bar(0.0..=1.0, 0.0).into()
    };

    let item_anim = kit.motion().to_set(
        key!(stage.kind as u8).with(&(scope, stage.icon_texture.id())),
        QUICK,
        if running { ITEM_ACTIVE } else { ITEM_INACTIVE },
    );
    let reveal = kit.motion().enter(
        key!(stage.kind as u8).with(&(scope, stage.icon_texture.id())),
        Curve::spring(SpringParams::new(0.0, Duration::from_millis(240))),
        0.0_f32,
        if running && details.is_some() {
            1.0
        } else {
            0.0
        },
    );
    let reveal_activity = reveal.clone();
    let details = details.map(|content| {
        super::details::view(
            container(content).padding(Padding::ZERO.top(8.0)).into(),
            reveal,
            running,
            pixel_snap,
        )
    });
    let bar_activity = bar_anim.clone();
    let item_activity = item_anim.clone();
    let moving = move || {
        icon_activity.icon_scale.is_animating()
            || icon_activity.icon_opacity.is_animating()
            || icon_activity.icon_physical_size.is_animating()
            || label_activity.size.is_animating()
            || label_activity.weight.is_animating()
            || swap_activity.is_animating()
            || bar_activity.opacity.is_animating()
            || bar_activity.offset_y.is_animating()
            || bar_activity.padding.is_animating()
            || item_activity.padding.is_animating()
            || reveal_activity.is_animating()
            || status_activity.is_animating()
    };

    let content = sized(
        container(
            column![
                head,
                sized(
                    layer(container(bar).style(|_| container::Style {
                        border: Border {
                            radius: Radius::from(kit.theme().radius.max),
                            ..Default::default()
                        },
                        ..Default::default()
                    }))
                    .cache(stage.bar_texture.clone())
                    .pixel_snap(texture_snap)
                    .opacity(bar_anim.opacity)
                    .live_at_rest(true)
                )
                .offset_y(bar_anim.offset_y)
                .padding(bar_anim.padding)
                .pixel_snap(pixel_snap)
            ]
            .extend(details),
        )
        .id(stage_id(stage, scope)),
    )
    .padding(item_anim.padding)
    .pixel_snap(pixel_snap);
    let content = super::activity::repaint(content, moving);

    content.into()
}

fn title(kind: OperationStage, state: &StageState) -> &'static str {
    use OperationStage as S;
    use StageState as St;

    match (kind, state) {
        (S::FetchManifest, St::Running { .. }) => "Fetching Manifest",
        (S::FetchManifest, St::Done(_) | St::DoneUnknown) => "Manifest Fetched",
        (S::FetchManifest, _) => "Fetch Manifest",

        (S::DownloadContent, _) => "Download Content",
        (S::PublishContent, _) => "Install Content",
        (S::CleanupFiles, St::Running { .. }) => "Cleaning Up Files",
        (S::CleanupFiles, St::Done(_) | St::DoneUnknown) => "Files Cleaned",
        (S::CleanupFiles, _) => "Cleanup Files",
        (S::DownloadBuild, St::Running { .. }) => "Downloading Build",
        (S::DownloadBuild, St::Done(_) | St::DoneUnknown) => "Build Downloaded",
        (S::DownloadBuild, _) => "Download Build",
        (S::InstallJava, St::Running { .. }) => "Installing Java",
        (S::InstallJava, St::Done(_) | St::DoneUnknown) => "Java Installed",
        (S::InstallJava, _) => "Install Java",
        (S::ValidateJava, St::Running { .. }) => "Validating Java",
        (S::ValidateJava, St::Done(_) | St::DoneUnknown) => "Java Validated",
        (S::ValidateJava, _) => "Validate Java",
        (S::DownloadLibs, St::Running { .. }) => "Downloading Libraries",
        (S::DownloadLibs, St::Done(_) | St::DoneUnknown) => "Libraries Downloaded",
        (S::DownloadLibs, _) => "Download Libraries",

        (S::DownloadAssets, St::Running { .. }) => "Downloading Assets",
        (S::DownloadAssets, St::Done(_) | St::DoneUnknown) => "Assets Downloaded",
        (S::DownloadAssets, _) => "Download Assets",

        (S::VerifyFiles, St::Running { .. }) => "Verifying Files",
        (S::VerifyFiles, St::Done(_) | St::DoneUnknown) => "Files Verified",
        (S::VerifyFiles, _) => "Verify Files",

        (S::RunModloaderProcessors, St::Running { .. }) => "Running Processors",
        (S::RunModloaderProcessors, St::Done(_) | St::DoneUnknown) => "Processors Completed",
        (S::RunModloaderProcessors, _) => "Run Processors",

        (S::ScanInstances, St::Running { .. }) => "Scanning Instances",
        (S::ScanInstances, St::Done(_) | St::DoneUnknown) => "Instances Scanned",
        (S::ScanInstances, _) => "Scan Instances",
    }
}

fn elapsed(d: Duration) -> String {
    let secs = d.as_secs_f64();

    if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        let whole = d.as_secs();
        format!("{}m {:02}s", whole / 60, whole % 60)
    }
}

/// The state the row is drawn in: a stage that has been running for less
/// than `ACTIVE_DELAY` is still drawn as pending.
fn presented(state: &StageState, now: Instant) -> &StageState {
    match state {
        StageState::Running { since, .. }
            if now.saturating_duration_since(*since) < ACTIVE_DELAY =>
        {
            &StageState::Pending
        }
        _ => state,
    }
}

fn show_alt(state: &StageState, now: Instant) -> bool {
    let StageState::Running {
        since,
        progress: Some(_),
    } = state
    else {
        return false;
    };

    let Some(after_delay) = now
        .saturating_duration_since(*since)
        .checked_sub(ALT_LABEL_DELAY)
    else {
        return false;
    };

    let cycle = ALT_LABEL_SHOWN + ALT_LABEL_HIDDEN;

    after_delay.as_millis() % cycle.as_millis() < ALT_LABEL_SHOWN.as_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_java_stages_have_pending_running_and_completed_labels() {
        let running = StageState::Running {
            since: Instant::now(),
            progress: None,
        };
        for (stage, pending, active, done) in [
            (
                OperationStage::InstallJava,
                "Install Java",
                "Installing Java",
                "Java Installed",
            ),
            (
                OperationStage::ValidateJava,
                "Validate Java",
                "Validating Java",
                "Java Validated",
            ),
        ] {
            assert_eq!(title(stage, &StageState::Pending), pending);
            assert_eq!(title(stage, &running), active);
            assert_eq!(title(stage, &StageState::Done(Duration::ZERO)), done);
            assert_eq!(title(stage, &StageState::Failed), pending);
        }
    }

    #[test]
    fn a_stage_that_just_started_is_drawn_as_pending() {
        let since = Instant::now();
        let state = StageState::Running {
            since,
            progress: Some((10, 10)),
        };

        assert_eq!(presented(&state, since), &StageState::Pending);
        assert_eq!(
            presented(&state, since + ACTIVE_DELAY - Duration::from_millis(1)),
            &StageState::Pending
        );
        assert_eq!(presented(&state, since + ACTIVE_DELAY), &state);
    }

    #[test]
    fn settled_states_are_drawn_as_they_are() {
        let now = Instant::now();

        for state in [
            StageState::Pending,
            StageState::Done(Duration::from_millis(3)),
            StageState::Failed,
        ] {
            assert_eq!(presented(&state, now), &state);
        }
    }
}
