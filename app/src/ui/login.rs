use iced::{
    alignment::Horizontal,
    font::Weight,
    widget::{column, container, image, rich_text, span, stack, Space},
    Alignment, ContentFit, Length, Padding,
};
use iced_luminate::{
    kit::ButtonSize,
    theme::typography::{styled_text, TextSize, TextStyle},
    Element,
};

use crate::{assets::POMPEII_BG, Launcher, Message};

pub fn view(app: &Launcher) -> Element<'_, Message> {
    let palette = &app.luminate.theme().palette;

    let heading_text = if app.pending_user_id.is_some() {
        "Подтверждение входа"
    } else {
        "Авторизация"
    };
    let subtitle_text = if app.pending_user_id.is_some() {
        "Введите код подтверждения из Telegram"
    } else {
        "Войдите в существующий аккаунт Place d’armes"
    };

    let header = column![
        styled_text(
            heading_text,
            TextStyle::text(TextSize::Lg, Weight::Semibold)
        )
        .color(palette.text_primary),
        styled_text(subtitle_text, TextStyle::text(TextSize::Sm, Weight::Normal))
            .color(palette.text_secondary),
    ]
    .spacing(4)
    .align_x(Horizontal::Center)
    .width(Length::Fill);

    let mut form = column![header, Space::new().height(34.0)]
        .align_x(Horizontal::Center)
        .width(Length::Fill);

    if app.pending_user_id.is_some() {
        form = form
            .push(
                app.luminate
                    .input("Код из Telegram", &app.code)
                    .label("Код подтверждения")
                    .on_input(Message::CodeChanged)
                    .on_submit(Message::VerifyCode),
            )
            .push(Space::new().height(26.0))
            .push(
                app.luminate
                    .button("Подтвердить")
                    .size(ButtonSize::Small)
                    .width(Length::Fill)
                    .on_press_maybe(
                        (!app.credential_store_unavailable && !app.logging_in)
                            .then_some(Message::VerifyCode),
                    ),
            );
    } else {
        let can_submit = !app.credential_store_unavailable
            && !app.logging_in
            && !app.username.trim().is_empty()
            && !app.password.is_empty();

        form = form
            .push(
                app.luminate
                    .input("Ник в игре", &app.username)
                    .label("Логин")
                    .on_input(Message::UsernameChanged),
            )
            .push(Space::new().height(15.0))
            .push(
                app.luminate
                    .input("Пароль от аккаунта", &app.password)
                    .label("Пароль")
                    .secure(true)
                    .on_input(Message::PasswordChanged)
                    .on_submit(Message::Login),
            )
            .push(Space::new().height(30.0))
            .push(
                app.luminate
                    .button("Войти")
                    .size(ButtonSize::Small)
                    .width(Length::Fill)
                    .on_press_maybe(can_submit.then_some(Message::Login)),
            );
    }

    if app.credential_store_unavailable {
        form = form.push(Space::new().height(12.0)).push(
            styled_text(
                "Системное хранилище учётных данных недоступно; вход отключён.",
                TextStyle::text(TextSize::Xs, Weight::Normal),
            )
            .color(palette.red.s600)
            .align_x(Horizontal::Center),
        );
    } else if !app.notice.is_empty() {
        form = form.push(Space::new().height(12.0)).push(
            styled_text(
                app.notice.as_str(),
                TextStyle::text(TextSize::Xs, Weight::Normal),
            )
            .color(palette.text_secondary)
            .align_x(Horizontal::Center),
        );
    }

    let register_url = app
        .config
        .as_ref()
        .map(|cfg| cfg.links.register.as_str())
        .filter(|url| !url.trim().is_empty())
        .unwrap_or("https://placedarmes.online/register")
        .to_owned();

    let register_link: Element<'_, Message> = rich_text![span("Перейти к регистрации на сайте")
        .underline(true)
        .link(register_url)]
    .on_link_click(Message::OpenLink)
    .font(TextStyle::text(TextSize::Sm, Weight::Normal).font())
    .size(TextSize::Sm.metrics().size)
    .line_height(TextStyle::text(TextSize::Sm, Weight::Normal).line_height())
    .color(palette.text_secondary)
    .into();

    let footer = column![
        styled_text(
            "Нет аккаунта?",
            TextStyle::text(TextSize::Sm, Weight::Normal),
        )
        .color(palette.text_secondary),
        register_link,
    ]
    .spacing(2)
    .align_x(Horizontal::Center);

    form = form.push(Space::new().height(18.0)).push(footer);

    let card_content = container(form).width(Length::Fill).padding(Padding {
        top: 26.0,
        right: 15.0,
        bottom: 18.0,
        left: 15.0,
    });

    let card = app
        .luminate
        .card("")
        .decorations(false)
        .width(400.0)
        .content(card_content);

    let bg = image(POMPEII_BG.clone())
        .width(Length::Fill)
        .height(Length::Fill)
        .content_fit(ContentFit::Cover);

    stack![
        bg,
        container(card)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}
