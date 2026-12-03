use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

pub(super) fn error_notification(
    title: &'static str,
    message: impl Into<SharedString>,
) -> Notification {
    error_notification_with_details(title, message.into(), None)
}

pub(super) fn error_details_notification(
    title: &'static str,
    message: impl Into<SharedString>,
    errors: Vec<String>,
) -> Notification {
    error_notification_with_details(title, message.into(), Some(errors.join("\n")))
}

pub(super) fn notification_copy_text(title: &str, message: &str, details: Option<&str>) -> String {
    let mut text = format!("{title}\n{message}");
    if let Some(details) = details.filter(|details| !details.is_empty()) {
        text.push('\n');
        text.push_str(details);
    }
    text
}

pub(super) fn notification_copy_row(text: SharedString) -> Div {
    div().flex().justify_end().child(
        Button::new("copy-notification")
            .icon(assets::IconName::Copy)
            .ghost()
            .xsmall()
            .tooltip("Copy notification")
            .accessibility_label("Copy notification")
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
            }),
    )
}

fn error_notification_with_details(
    title: &'static str,
    message: SharedString,
    details: Option<String>,
) -> Notification {
    let copy_text: SharedString =
        notification_copy_text(title, &message, details.as_deref()).into();
    let details: Option<SharedString> = details.map(Into::into);
    Notification::error(message)
        .title(title)
        .autohide(false)
        .content(move |_, _, _| {
            div()
                .flex()
                .flex_col()
                .when_some(details.clone(), |content, details| {
                    content.child(
                        div()
                            .id("error-details")
                            .max_h(px(180.))
                            .overflow_y_scrollbar()
                            .child(div().text_sm().child(details)),
                    )
                })
                .child(notification_copy_row(copy_text.clone()))
                .into_any_element()
        })
}

#[cfg(test)]
mod tests {
    use super::notification_copy_text;

    #[test]
    fn notification_copy_text_includes_full_message_and_details() {
        assert_eq!(
            notification_copy_text(
                "Playback error",
                "NanoDrive device 1: error\n原因",
                Some("first path\nsecond path")
            ),
            "Playback error\nNanoDrive device 1: error\n原因\nfirst path\nsecond path"
        );
        assert_eq!(
            notification_copy_text("Library scan complete", "12 tracks found", None),
            "Library scan complete\n12 tracks found"
        );
        assert_eq!(
            notification_copy_text("Error", "message", Some("")),
            "Error\nmessage"
        );
    }
}
