use iced::{
    font::Weight,
    widget::{column, container, row, rule, scrollable, Space},
    Alignment, Background, Length, Padding,
};
use iced_luminate::{
    kit::{ButtonHierarchy, ButtonSize},
    theme::typography::{styled_text, DisplaySize, TextSize, TextStyle},
    Element,
};

use crate::{Launcher, Message};

pub fn view(app: &Launcher) -> Element<'_, Message> {
    let palette = &app.luminate.theme().palette;

    let mut content = column![].spacing(0).width(Length::Fill);

    if let Some(profile) = &app.profile {
        content = content
            .push(
                styled_text("Аккаунт", TextStyle::text(TextSize::Sm, Weight::Normal))
                    .color(palette.text_tertiary),
            )
            .push(Space::new().height(2.0))
            .push(
                styled_text(
                    profile.username.as_str(),
                    TextStyle::display(DisplaySize::Lg, Weight::Medium),
                )
                .color(palette.text_primary),
            );

        if !profile.role.trim().is_empty() {
            content = content.push(Space::new().height(2.0)).push(
                styled_text(
                    profile.role.as_str(),
                    TextStyle::text(TextSize::Lg, Weight::Medium),
                )
                .color(palette.text_secondary),
            );
        }

        if let Some(created_at) = &app.account_created_at {
            content = content.push(Space::new().height(6.0)).push(
                styled_text(
                    format!("На проекте с {created_at}"),
                    TextStyle::text(TextSize::Lg, Weight::Medium),
                )
                .color(palette.text_secondary),
            );
        }

        let sign_out_enabled = !app.preparing_build
            && !app.signing_out
            && app.syncing.is_none()
            && app.launching_instance.is_none();

        content = content.push(Space::new().height(24.0)).push(
            app.luminate
                .button("Выйти")
                .hierarchy(ButtonHierarchy::Destructive)
                .size(ButtonSize::Small)
                .on_press_maybe(sign_out_enabled.then_some(Message::SignOut)),
        );
    }

    content = content
        .push(Space::new().height(32.0))
        .push(rule::horizontal(1))
        .push(Space::new().height(24.0))
        .push(
            styled_text("Параметры", TextStyle::text(TextSize::Sm, Weight::Normal))
                .color(palette.text_tertiary),
        )
        .push(Space::new().height(12.0));

    if let Some(config) = &app.config {
        content = content
            .push(
                row![
                    styled_text(
                        format!(
                            "Выделено RAM: {} МБ ({}–{} МБ)",
                            app.ram_mb, config.ram_limits.min_mb, config.ram_limits.max_mb
                        ),
                        TextStyle::text(TextSize::Md, Weight::Normal),
                    )
                    .color(palette.text_primary),
                    Space::new().width(Length::Fill),
                    app.luminate
                        .button("−")
                        .hierarchy(ButtonHierarchy::Secondary)
                        .size(ButtonSize::Small)
                        .on_press(Message::AdjustRam(-1)),
                    app.luminate
                        .button("+")
                        .hierarchy(ButtonHierarchy::Secondary)
                        .size(ButtonSize::Small)
                        .on_press(Message::AdjustRam(1)),
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            )
            .push(Space::new().height(16.0));
    }

    content = content
        .push(
            row![
                styled_text(
                    if app.allow_http {
                        "Небезопасный HTTP: разрешён"
                    } else {
                        "Небезопасный HTTP: отключён (только HTTPS)"
                    },
                    TextStyle::text(TextSize::Md, Weight::Normal),
                )
                .color(palette.text_primary),
                Space::new().width(Length::Fill),
                app.luminate
                    .button(if app.allow_http {
                        "Отключить HTTP"
                    } else {
                        "Разрешить HTTP"
                    })
                    .hierarchy(if app.allow_http {
                        ButtonHierarchy::Destructive
                    } else {
                        ButtonHierarchy::Secondary
                    })
                    .size(ButtonSize::Small)
                    .on_press(Message::ToggleAllowHttp),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Length::Fill),
        )
        .push(Space::new().height(12.0));

    if !app.notice.is_empty() {
        content = content.push(Space::new().height(8.0)).push(
            styled_text(
                app.notice.as_str(),
                TextStyle::text(TextSize::Sm, Weight::Normal),
            )
            .color(palette.text_secondary),
        );
    }

    container(scrollable(content).width(Length::Fill).height(Length::Fill))
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding {
            top: 17.0,
            right: 21.0,
            bottom: 21.0,
            left: 15.0,
        })
        .style(|theme| container::Style {
            background: Some(Background::Color(theme.palette.gray.s35)),
            ..Default::default()
        })
        .into()
}
