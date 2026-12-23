use iced::{
    alignment::Horizontal,
    font::Weight,
    widget::{container, Space},
    Alignment, Color, Length,
};
use iced_luminate::{
    kit::{ButtonHierarchy, ButtonSize},
    theme::typography::{styled_text, TextSize, TextStyle},
    widget::sidebar::Style as SidebarStyle,
    Element,
};

use crate::{assets::icons::SETTINGS_02, Launcher, Message, Page};

pub fn view(app: &Launcher) -> Element<'_, Message> {
    let mut items: Vec<Element<'_, Message>> = Vec::with_capacity(app.servers.len() + 3);

    if app.servers.is_empty() {
        let palette = &app.luminate.theme().palette;
        let label = if app.servers_loaded {
            "Нет доступных серверов"
        } else {
            "Загрузка серверов…"
        };
        items.push(Space::new().height(Length::Fill).into());
        items.push(
            container(
                styled_text(label, TextStyle::text(TextSize::Sm, Weight::Normal))
                    .color(palette.text_tertiary)
                    .align_x(Horizontal::Center),
            )
            .width(Length::Fill)
            .align_x(Alignment::Center)
            .into(),
        );
    } else {
        for server in &app.servers {
            let selected = app.page == Page::Servers
                && app.selected_server.as_deref() == Some(server.id.as_str());
            let hierarchy = if selected {
                ButtonHierarchy::Secondary
            } else {
                ButtonHierarchy::Tertiary
            };

            items.push(
                app.luminate
                    .button(server.name.as_str())
                    .hierarchy(hierarchy)
                    .size(ButtonSize::Medium)
                    .width(Length::Fill)
                    .align_x(Horizontal::Left)
                    .on_press(Message::SelectServer(server.id.clone()))
                    .into(),
            );
        }
    }

    items.push(Space::new().height(Length::Fill).into());

    let settings_hierarchy = if app.page == Page::Settings {
        ButtonHierarchy::Secondary
    } else {
        ButtonHierarchy::Tertiary
    };

    items.push(
        app.luminate
            .icon_button(SETTINGS_02.clone())
            .hierarchy(settings_hierarchy)
            .size(ButtonSize::Small)
            .on_press(Message::Navigate(Page::Settings))
            .into(),
    );

    app.luminate
        .sidebar(items)
        .width(200.0)
        .height(Length::Fill)
        .padding(10.0)
        .spacing(10.0)
        .style(|theme| SidebarStyle {
            background: Color::WHITE,
            hover_overlay: theme.sidebar.hover_overlay,
            icon: theme.sidebar.icon,
            edge_shadow: theme.sidebar.edge_shadow,
        })
        .into()
}
