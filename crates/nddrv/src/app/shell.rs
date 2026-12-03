use gpui_kit::component::Colorize;
use gpui_kit::*;

use super::{
    ACCENT_COLOR, ActiveTheme, AppView, Button, ButtonCustomVariant, ButtonVariants,
    DetailsSelection, FluentBuilder, Page, Sizable,
};

impl AppView {
    pub(super) fn navigation(&self, cx: &mut Context<Self>) -> Div {
        div()
            .w(px(52.))
            .h_full()
            .bg(rgb(0x1b2530))
            .p_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                Button::new("library-icon")
                    .icon(assets::IconName::FolderOpen)
                    .tooltip("Library")
                    .accessibility_label("Library")
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.focus.focus(window, cx);
                        view.page = Page::Library;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .relative()
                    .child(
                        Button::new("piano-icon")
                            .icon(assets::IconName::Piano)
                            .tooltip("Piano roll")
                            .accessibility_label("Piano roll")
                            .toggled(self.page == Page::Piano)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.focus.focus(window, cx);
                                view.page = Page::Piano;
                                cx.notify();
                            })),
                    )
                    .when(self.playing.is_some(), |node| {
                        node.child(
                            div()
                                .absolute()
                                .top_0()
                                .right_0()
                                .size(px(8.))
                                .rounded_full()
                                .bg(rgb(ACCENT_COLOR)),
                        )
                    }),
            )
            .child(
                div()
                    .relative()
                    .child(
                        Button::new("devices-icon")
                            .icon(assets::IconName::Cable)
                            .tooltip(
                                if self.mame_server.is_some() && self.mame_status != "Starting..." {
                                    "Devices · MAME server running"
                                } else {
                                    "Devices"
                                },
                            )
                            .accessibility_label(
                                if self.mame_server.is_some() && self.mame_status != "Starting..." {
                                    "Devices, MAME server running"
                                } else {
                                    "Devices"
                                },
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.page = Page::Devices;
                                view.refresh_ports(cx);
                            })),
                    )
                    .when(
                        self.mame_server.is_some() && self.mame_status != "Starting...",
                        |node| {
                            node.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .right_0()
                                    .size(px(8.))
                                    .rounded_full()
                                    .bg(rgb(ACCENT_COLOR)),
                            )
                        },
                    ),
            )
    }

    pub(super) fn status_bar(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_2()
            .bg(rgb(0x243441))
            .text_sm()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(self.status.clone()),
            )
            .when_some(
                selection_status(
                    self.details_selection,
                    self.selected_tracks.len(),
                    self.selected_queue.len(),
                ),
                |bar, status| {
                    bar.child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(0xa6b6c3))
                            .child(status),
                    )
                },
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(rgb(0xa6b6c3))
                    .child(concat!("v", env!("CARGO_PKG_VERSION"))),
            )
            .when_some(self.update_available.clone(), |bar, version| {
                let url =
                    format!("https://github.com/h1romas4/chipstream/releases/tag/nddrv-v{version}");
                let previous_idle: Hsla = rgb(0x0078d4).into();
                let blue = ButtonCustomVariant::new(cx)
                    .color(previous_idle)
                    .foreground(rgb(0xffffff).into())
                    .hover(previous_idle.mix_oklab(cx.theme().transparent, 0.2))
                    .active(rgb(0x005a9e).into());
                bar.child(
                    Button::new("update-available")
                        .label(format!("Update available: v{version}"))
                        .custom(blue)
                        // Custom variants tint their normal color, so override the background.
                        .bg(rgb(0x006cbe))
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                )
            })
            .child(
                Button::new("keyboard-shortcuts")
                    .label("?")
                    .ghost()
                    .xsmall()
                    .tooltip("Keyboard shortcuts")
                    .accessibility_label("Keyboard shortcuts")
                    .on_click(
                        cx.listener(|view, _, window, cx| view.open_shortcuts_dialog(window, cx)),
                    ),
            )
            .child(
                Button::new("settings")
                    .icon(assets::IconName::Settings)
                    .ghost()
                    .xsmall()
                    .tooltip("Settings")
                    .accessibility_label("Settings")
                    .on_click(cx.listener(|view, _, window, cx| view.open_settings(window, cx))),
            )
    }
}

fn selection_status(selection: DetailsSelection, music: usize, playlist: usize) -> Option<String> {
    let (label, count) = match selection {
        DetailsSelection::Music => ("Music", music),
        DetailsSelection::Playlist => ("Playlist", playlist),
    };
    (count > 1).then(|| format!("{label}: {count} selected"))
}

#[cfg(test)]
mod tests {
    use super::{DetailsSelection, selection_status};

    #[test]
    fn selection_status_follows_latest_list_and_requires_multiple_tracks() {
        assert_eq!(
            selection_status(DetailsSelection::Music, 3, 5).as_deref(),
            Some("Music: 3 selected")
        );
        assert_eq!(
            selection_status(DetailsSelection::Playlist, 3, 5).as_deref(),
            Some("Playlist: 5 selected")
        );
        assert_eq!(selection_status(DetailsSelection::Music, 1, 5), None);
        assert_eq!(selection_status(DetailsSelection::Playlist, 3, 0), None);
    }
}
