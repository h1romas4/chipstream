use gpui_kit::component::label::Label;
use gpui_kit::*;
use std::path::Path;

use super::{
    ACCENT_COLOR, AppView, Button, GainControl, PathBuf, Slider, SliderEvent, SliderState,
    SliderValue, WindowExt, error_notification,
};

#[cfg(any(windows, test))]
fn windows_display_path(path: &str) -> String {
    let Some(rest) = path.strip_prefix(r"\\?\") else {
        return path.to_owned();
    };
    if rest
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("UNC\\"))
    {
        return format!(r"\\{}", &rest[4..]);
    }
    let bytes = rest.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        return rest.to_owned();
    }
    path.to_owned()
}

fn display_folder_path(path: &Path) -> String {
    let text = path.display().to_string();
    #[cfg(windows)]
    return windows_display_path(&text);
    #[cfg(not(windows))]
    text
}

impl AppView {
    pub(super) fn open_folder_properties(
        &mut self,
        directory: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let adjustment = self.config.folder_volume_adjustment(&directory);
        let slider = cx.new(|_| {
            SliderState::new()
                .min(-20.)
                .max(20.)
                .step(1.)
                .default_value(f32::from(adjustment))
        });
        let event_directory = directory.clone();
        let subscription =
            cx.subscribe(&slider, move |view: &mut Self, _, event, cx| match event {
                SliderEvent::Change(SliderValue::Single(value)) => {
                    view.update_folder_volume_adjustment(&event_directory, *value as i8);
                    view.folder_properties_save_pending = Some(std::time::Instant::now());
                    cx.notify();
                    cx.refresh_windows();
                }
                SliderEvent::Release(SliderValue::Single(_)) => {
                    view.folder_properties_save_pending = None;
                    view.save();
                }
                _ => {}
            });
        self.folder_volume_control = Some(GainControl {
            slider: slider.clone(),
            _subscription: subscription,
        });
        let view = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let value = match slider.read(cx).value() {
                SliderValue::Single(value) => value,
                SliderValue::Range(_, _) => unreachable!("folder volume is a single slider"),
            };
            let reset_view = view.clone();
            let reset_directory = directory.clone();
            let reset_slider = slider.clone();
            dialog
                .title("Folder properties")
                .width(px(520.))
                .centered()
                .child(
                    div()
                        .p_3()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(0xa6b6c3))
                                .child(display_folder_path(&directory)),
                        )
                        .child(Label::new("Volume adjustment").text_sm())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    Slider::new(&slider)
                                        .accessibility_label("Folder volume adjustment")
                                        .bg(rgb(ACCENT_COLOR))
                                        .flex_1(),
                                )
                                .child(
                                    div()
                                        .w(px(48.))
                                        .text_right()
                                        .text_sm()
                                        .child(format!("{value:+.0}%")),
                                ),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(0xa6b6c3))
                                .child("Applies to emulation audio only. Amplification may clip."),
                        ),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("folder-properties-reset")
                                .label("Reset")
                                .on_click(move |_, window, cx| {
                                    reset_slider.update(cx, |slider, cx| {
                                        slider.set_value(0., window, cx);
                                    });
                                    let _ = reset_view.update(cx, |view, cx| {
                                        view.update_folder_volume_adjustment(&reset_directory, 0);
                                        view.folder_properties_save_pending = None;
                                        view.save();
                                        cx.notify();
                                    });
                                    cx.refresh_windows();
                                }),
                        )
                        .child(
                            Button::new("folder-properties-close")
                                .label("Close")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                )
        });
    }

    fn update_folder_volume_adjustment(&mut self, directory: &std::path::Path, value: i8) {
        if let Err(error) = self.config.set_folder_volume_adjustment(directory, value) {
            self.pending_errors
                .push(error_notification("Folder volume error", error.to_string()));
            return;
        }
        let playing_directory = self
            .playing
            .and_then(|index| self.config.playlist.get(index))
            .and_then(|path| path.parent());
        if playing_directory == Some(directory)
            && let Err(error) = self.player.set_folder_volume_adjustment(value)
        {
            self.pending_errors
                .push(error_notification("Folder volume error", error.to_string()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::windows_display_path;

    #[test]
    fn windows_paths_display_without_extended_prefix_when_possible() {
        assert_eq!(
            windows_display_path(r"\\?\C:\Users\music\album"),
            r"C:\Users\music\album"
        );
        assert_eq!(
            windows_display_path(r"\\?\UNC\server\share\album"),
            r"\\server\share\album"
        );
        assert_eq!(
            windows_display_path(r"\\?\unc\server\share"),
            r"\\server\share"
        );
        for path in [
            r"C:\music",
            r"\\server\share",
            r"\\?\Volume{123}\music",
            r"\\?\C:relative",
        ] {
            assert_eq!(windows_display_path(path), path);
        }
    }
}
