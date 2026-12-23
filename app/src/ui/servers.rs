use iced::{
    alignment::{Horizontal, Vertical},
    border,
    font::Weight,
    widget::{column, container, row, scrollable, stack, Space},
    Alignment, Background, Border, Color, Length, Padding, Shadow, Vector,
};
use iced_luminate::animate::{
    curves::SMOOTH,
    gradient::{Gradient, LineOffset, Side},
    key,
};
use iced_luminate::{
    kit::ButtonHierarchy,
    theme::typography::{styled_text, DisplaySize, TextSize, TextStyle},
    Element, Theme,
};
use iced_texture_cache::{frosted, gradient, layer};

use crate::{
    assets::{
        icons::{PLAY, X_CIRCLE},
        SERVER_BG,
    },
    components::{
        cover_image::cover_image, expand_panel::expand_panel,
        progress_display::view::ProgressDisplay,
    },
    Launcher, Message,
};

const REST_PANEL_HEIGHT: f32 = 302.0;

pub fn view(app: &Launcher) -> Element<'_, Message> {
    let theme = app.luminate.theme();
    let palette = &theme.palette;

    let selected_server = app
        .selected_server
        .as_ref()
        .and_then(|id| app.servers.iter().find(|s| &s.id == id))
        .or_else(|| app.servers.first());

    let Some(server) = selected_server else {
        let empty_text = if app.servers_loaded {
            "Нет доступных серверов"
        } else {
            "Список серверов загружается…"
        };
        return container(
            styled_text(empty_text, TextStyle::text(TextSize::Md, Weight::Normal))
                .color(palette.text_secondary),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(|theme: &Theme| container::Style {
            background: Some(Background::Color(theme.palette.gray.s35)),
            ..Default::default()
        })
        .into();
    };

    let is_installing_or_syncing = app.preparing_build || app.syncing.is_some();
    let is_launching = app.launching_instance.is_some();
    let is_running = app.running_instance.is_some();
    let is_installed = app.installed_servers.contains(&server.id);
    let is_busy = is_installing_or_syncing || is_launching;
    let expand_panel_flag = is_installing_or_syncing;

    let expand_anim = app.luminate.motion().to(
        key!(),
        SMOOTH,
        if expand_panel_flag { 1.0_f32 } else { 0.0_f32 },
    );
    let expanded_factor = expand_anim.get().clamp(0.0, 1.0);

    let button_padding = Padding {
        top: 11.0,
        right: 16.0,
        bottom: 11.0,
        left: 12.0,
    };

    let action_button: Element<'_, Message> = if is_installing_or_syncing {
        app.luminate
            .icon_button(X_CIRCLE.clone())
            .label("Отменить")
            .hierarchy(ButtonHierarchy::Secondary)
            .padding(button_padding)
            .on_press(Message::CancelBuild)
            .into()
    } else if is_running {
        app.luminate
            .icon_button(X_CIRCLE.clone())
            .label("Остановить")
            .hierarchy(ButtonHierarchy::Secondary)
            .padding(button_padding)
            .on_press(Message::StopGame)
            .into()
    } else if is_launching {
        app.luminate
            .icon_button(PLAY.clone())
            .label("Запуск…")
            .hierarchy(ButtonHierarchy::Primary)
            .padding(button_padding)
            .into()
    } else if is_installed {
        app.luminate
            .icon_button(PLAY.clone())
            .label("Играть")
            .hierarchy(ButtonHierarchy::Primary)
            .padding(button_padding)
            .on_press_maybe((!app.signing_out && !is_busy).then_some(Message::LaunchSelected))
            .into()
    } else {
        app.luminate
            .icon_button(PLAY.clone())
            .label("Установить")
            .hierarchy(ButtonHierarchy::Primary)
            .padding(button_padding)
            .on_press_maybe((!app.signing_out && !is_busy).then_some(Message::InstallSelected))
            .into()
    };

    let title_style = TextStyle {
        size: 32.0,
        line_height: DisplaySize::Sm.metrics().line_height,
        weight: Weight::Semibold,
        slant: iced::font::Style::Normal,
    };
    let server_title = styled_text(server.name.as_str(), title_style).color(palette.text_primary);

    let online_label = format!("{} Онлайн", server.online_players);
    let online_badge = container(
        styled_text(online_label, TextStyle::text(TextSize::Sm, Weight::Medium))
            .color(Color::WHITE),
    )
    .padding(Padding {
        top: 8.0,
        right: 16.0,
        bottom: 8.0,
        left: 16.0,
    })
    .style(|_| {
        let green = Color::from_rgb8(71, 205, 137);
        container::Style {
            background: Some(Background::Color(green)),
            border: Border {
                radius: border::Radius::from(9999.0),
                ..Default::default()
            },
            shadow: Shadow {
                color: Color::from_rgba8(71, 205, 137, 0.45),
                offset: Vector::ZERO,
                blur_radius: 12.0,
            },
            ..Default::default()
        }
    });

    let header_row = row![
        action_button,
        Space::new().width(20.0),
        server_title,
        Space::new().width(Length::Fill),
        online_badge,
    ]
    .align_y(Alignment::Center)
    .width(Length::Fill);

    let body: Element<'_, Message> = if expand_panel_flag || expanded_factor > 0.15 {
        if !app.stages.items().is_empty() {
            ProgressDisplay::new(app.stages.items())
                .height(440.0)
                .padding(Padding::from(4.0))
                .view(&app.luminate)
        } else {
            column![
                styled_text(
                    if app.notice.is_empty() {
                        "Подготовка сборки…"
                    } else {
                        app.notice.as_str()
                    },
                    TextStyle::text(TextSize::Md, Weight::Medium),
                )
                .color(palette.text_primary),
                app.luminate
                    .progress_bar(0.0..=1.0, 0.0)
                    .indeterminate(true),
            ]
            .spacing(12)
            .width(Length::Fill)
            .into()
        }
    } else {
        let description_text = if !server.description.trim().is_empty() {
            server.description.as_str()
        } else if !server.short_description.trim().is_empty() {
            server.short_description.as_str()
        } else {
            "Описание сервера пока не добавлено."
        };

        let mut content_col = column![styled_text(
            description_text,
            TextStyle::text(TextSize::Md, Weight::Normal),
        )
        .color(palette.text_primary),]
        .spacing(12)
        .width(Length::Fill);

        if !app.notice.is_empty() {
            content_col = content_col.push(
                styled_text(
                    app.notice.as_str(),
                    TextStyle::text(TextSize::Sm, Weight::Normal),
                )
                .color(palette.text_secondary),
            );
        }

        scrollable(content_col)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    };

    let body_top_gap = if expand_panel_flag || expanded_factor > 0.15 {
        36.0
    } else {
        40.0
    };

    let panel_foreground = container(
        column![header_row, Space::new().height(body_top_gap), body]
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .padding(Padding {
        top: 17.0,
        right: 21.0,
        bottom: 21.0,
        left: 21.0,
    });

    let bottom_surface = Color::from_rgb8(245, 245, 245);
    let top_tint = if expand_panel_flag {
        Color::from_rgba8(255, 255, 255, 0.76)
    } else {
        Color::from_rgba8(245, 245, 245, 0.72)
    };
    let mid_surface = if expand_panel_flag {
        Color::WHITE
    } else {
        bottom_surface
    };

    let panel_gradient = Gradient::linear(Side::Bottom)
        .stop(top_tint)
        .stop_at(mid_surface, LineOffset::percent(60.0))
        .stop(bottom_surface);

    let panel_content = stack![
        frosted(app.server_bg_cache.clone())
            .radius(32.0)
            .width(Length::Fill)
            .height(Length::Fill),
        gradient(panel_gradient)
            .width(Length::Fill)
            .height(Length::Fill),
        panel_foreground,
    ];

    let glow_layer = layer(
        stack![
            container(Space::new())
                .width(Length::Fill)
                .height(Length::Fill)
                .style(move |_| iced::widget::container::Style {
                    background: Some(Background::Color(bottom_surface)),
                    ..Default::default()
                }),
            cover_image(SERVER_BG.clone())
                .scale(1.5)
                .align(Horizontal::Right, Vertical::Bottom),
        ]
        .width(Length::Fill)
        .height(Length::Fill),
    )
    .cache(app.server_bg_cache.clone());

    let server_image = column![
        cover_image(SERVER_BG.clone()).align(Horizontal::Right, Vertical::Bottom),
        Space::new().height(REST_PANEL_HEIGHT),
    ]
    .width(Length::Fill)
    .height(Length::Fill);

    stack![
        glow_layer,
        server_image,
        container(expand_panel(panel_content, REST_PANEL_HEIGHT, expand_anim))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Vertical::Bottom),
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}
