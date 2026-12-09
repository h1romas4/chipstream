use crate::library::{FOLDER_VOLUME_MAX_DB, FOLDER_VOLUME_MIN_DB, folder_volume_gain};
use gpui_kit::component::label::Label;
use gpui_kit::*;

use super::{
    ACCENT_COLOR, AppView, Button, GainControl, PathBuf, Slider, SliderEvent, SliderState,
    SliderValue, WindowExt, error_notification,
};

impl AppView {
    pub(super) fn open_folder_properties(
        &mut self,
        directory: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let adjustment = self.config.folder_volume(&directory);
        let slider = cx.new(|_| {
            SliderState::new()
                .min(FOLDER_VOLUME_MIN_DB)
                .max(FOLDER_VOLUME_MAX_DB)
                .step(0.5)
                .default_value(adjustment)
        });
        let event_directory = directory.clone();
        let subscription =
            cx.subscribe(&slider, move |view: &mut Self, _, event, cx| match event {
                SliderEvent::Change(SliderValue::Single(value)) => {
                    view.update_folder_volume(&event_directory, *value);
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
            let volume = view
                .upgrade()
                .map_or(0.0, |view| view.read(cx).config.folder_volume(&directory));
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
                                        .w(px(70.))
                                        .text_right()
                                        .text_sm()
                                        .child(format!("{volume:+.1} dB")),
                                ),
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
                                        view.update_folder_volume(&reset_directory, 0.0);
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

    fn update_folder_volume(&mut self, directory: &std::path::Path, db: f32) {
        if let Err(error) = self.config.set_folder_volume(directory, db) {
            self.pending_errors
                .push(error_notification("Folder volume error", error.to_string()));
            return;
        }
        self.apply_folder_volume(directory);
    }

    fn apply_folder_volume(&mut self, directory: &std::path::Path) {
        let playing_directory = self
            .playing
            .and_then(|index| self.config.playlist.get(index))
            .and_then(|path| path.parent());
        if playing_directory == Some(directory)
            && let Err(error) = self
                .player
                .set_folder_volume_gain(folder_volume_gain(self.config.folder_volume(directory)))
        {
            self.pending_errors
                .push(error_notification("Folder volume error", error.to_string()));
        }
    }
}
