use gpui_kit::component::kbd::Kbd;
use gpui_kit::*;

use super::{
    AppView, Button, ButtonVariants, Cell, DEVICE_DEFAULT_SAMPLE_RATE, Disableable, HEADING_WEIGHT,
    MetadataLanguage, NumberFieldOptions, Rc, RefCell, SYSTEM_DEFAULT_AUDIO_DEVICE,
    ScrollableElement, SettingField, SettingGroup, SettingItem, SettingPage, Settings, Sizable,
    WindowExt, audio_device_options, audio_sample_rate_options, diagnostics, error_notification,
    notices, playback, recording, scrollbar, setting_path_display, show_all_audio_devices_field,
};

impl AppView {
    pub(super) fn open_shortcuts_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let show_quit_shortcut = cfg!(target_os = "macos");
        window.open_dialog(cx, move |dialog, _, _| {
            let mut content = div()
                .flex()
                .flex_col()
                .gap_4()
                .child(shortcut_section(
                    "Playback and search",
                    &[
                        ("Ctrl+F / Cmd+F", "Focus Library search"),
                        ("F5", "Play or resume (Library / Piano)"),
                        ("Shift+F5", "Stop playback (Library / Piano)"),
                        ("Left / Right", "Seek backward / forward 5 seconds (Piano)"),
                    ],
                ))
                .child(shortcut_section(
                    "Focused list",
                    &[
                        ("Ctrl+A / Cmd+A", "Select all"),
                        ("Up / Down", "Move selection"),
                        ("Shift+Up / Shift+Down", "Extend selection"),
                        ("Enter", "Add selected Music tracks to Playlist"),
                        ("Enter", "Play selected Playlist track"),
                        ("Delete", "Remove selected Playlist tracks"),
                    ],
                ))
                .child(shortcut_section(
                    "Music albums",
                    &[
                        ("Ctrl/Cmd+Shift+Left", "Collapse all albums"),
                        ("Ctrl/Cmd+Shift+Right", "Expand all albums"),
                    ],
                ))
                .child(shortcut_section(
                    "Search suggestions",
                    &[
                        ("Up / Down", "Move through suggestions"),
                        ("Esc", "Dismiss suggestions"),
                    ],
                ));
            if show_quit_shortcut {
                content =
                    content.child(shortcut_section("Application", &[("Cmd+Q", "Quit NDDRV")]));
            }
            dialog
                .title("Keyboard shortcuts")
                .width(px(520.))
                .centered()
                .child(content.p_3())
        });
    }

    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let output_diagnostics =
            playback::audio_output_devices().map_err(|error| format!("{error:#}"));
        let output_devices = match &output_diagnostics {
            Ok(devices) => devices.clone(),
            Err(error) => {
                self.pending_errors
                    .push(error_notification("Audio device error", error.clone()));
                cx.notify();
                Vec::new()
            }
        };
        let selected_output_device = self.config.audio_output_device.clone();
        let selected_sample_rate = self.config.audio_sample_rate;
        let sample_rates = match playback::audio_sample_rates(selected_output_device.as_deref()) {
            Ok(rates) => rates,
            Err(error) => {
                self.pending_errors.push(error_notification(
                    "Audio sample rate error",
                    format!("{error:#}"),
                ));
                cx.notify();
                Vec::new()
            }
        };
        let sample_rate_options = Rc::new(RefCell::new(audio_sample_rate_options(
            &sample_rates,
            selected_sample_rate,
        )));
        let input_diagnostics = recording::input_devices().map_err(|error| format!("{error:#}"));
        let input_devices = match &input_diagnostics {
            Ok(devices) => devices.clone(),
            Err(error) => {
                self.pending_errors.push(error_notification(
                    "Audio input device error",
                    error.clone(),
                ));
                cx.notify();
                Vec::new()
            }
        };
        let mut input_rate_options: Vec<(SharedString, SharedString)> =
            vec![(DEVICE_DEFAULT_SAMPLE_RATE.into(), "Device default".into())];
        for rate in [
            22_050, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000,
        ] {
            input_rate_options.push((rate.to_string().into(), format!("{rate} Hz").into()));
        }
        let view = cx.weak_entity();
        let show_all_audio_devices = Rc::new(Cell::new(false));
        let notices_scroll = UniformListScrollHandle::new();
        window.open_dialog(cx, move |dialog, window, cx| {
            let viewport = window.viewport_size();
            let dialog_width = px((viewport.width.as_f32() - 32.).clamp(240., 900.));
            let settings_height = px((viewport.height.as_f32() - 160.).clamp(200., 500.));
            let notices_height = px((settings_height.as_f32() - 150.).max(80.));
            let diagnostics_view = view.clone();
            let diagnostic_outputs = output_diagnostics.clone();
            let diagnostic_inputs = input_diagnostics.clone();
            let selected_output = view
                .upgrade()
                .and_then(|view| view.read(cx).config.audio_output_device.clone());
            let selected_input = view
                .upgrade()
                .and_then(|view| view.read(cx).config.recording.input_device.clone());
            let filter_linux = cfg!(target_os = "linux") && !show_all_audio_devices.get();
            let output_options =
                audio_device_options(&output_devices, selected_output.as_deref(), filter_linux, false);
            let input_options =
                audio_device_options(&input_devices, selected_input.as_deref(), filter_linux, true);
            let recording_get = view.clone();
            let recording_set = view.clone();
            let recording_field = SettingField::checkbox(
                move |cx| {
                    recording_get
                        .upgrade()
                        .is_some_and(|view| view.read(cx).config.recording.enabled)
                },
                move |enabled, cx| {
                    let _ = recording_set.update(cx, |view, cx| {
                        view.config.recording.enabled = enabled;
                        view.save();
                        cx.notify();
                    });
                },
            )
            .default_value(false);
            let input_get = view.clone();
            let input_set = view.clone();
            let input_field = SettingField::scrollable_dropdown(
                input_options.clone(),
                move |cx| {
                    input_get
                        .upgrade()
                        .and_then(|view| view.read(cx).config.recording.input_device.clone())
                        .unwrap_or_else(|| SYSTEM_DEFAULT_AUDIO_DEVICE.into())
                        .into()
                },
                move |value, cx| {
                    let _ = input_set.update(cx, |view, cx| {
                        let device = (value.as_ref() != SYSTEM_DEFAULT_AUDIO_DEVICE)
                            .then(|| value.to_string());
                        if view.config.recording.input_device != device {
                            view.config.recording.sample_rate = None;
                        }
                        view.config.recording.input_device = device;
                        view.save();
                        cx.notify();
                    });
                },
            )
            .default_value(SYSTEM_DEFAULT_AUDIO_DEVICE)
            .max_w(px(280.));
            let input_rate_get = view.clone();
            let input_rate_set = view.clone();
            let input_rate_field = SettingField::dropdown(
                input_rate_options.clone(),
                move |cx| {
                    input_rate_get
                        .upgrade()
                        .and_then(|view| view.read(cx).config.recording.sample_rate)
                        .map_or_else(
                            || DEVICE_DEFAULT_SAMPLE_RATE.into(),
                            |rate| rate.to_string().into(),
                        )
                },
                move |value, cx| {
                    let _ = input_rate_set.update(cx, |view, cx| {
                        view.config.recording.sample_rate =
                            if value.as_ref() == DEVICE_DEFAULT_SAMPLE_RATE {
                                None
                            } else {
                                value.parse().ok()
                            };
                        view.save();
                        cx.notify();
                    });
                },
            )
            .default_value(DEVICE_DEFAULT_SAMPLE_RATE);
            let folder_view = view.clone();
            let folder_field = SettingField::render(move |_, _, cx| {
                let path = folder_view
                    .upgrade()
                    .and_then(|view| view.read(cx).config.recording.output_directory.clone());
                let choose_view = folder_view.clone();
                let clear_view = folder_view.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .w_full()
                    .min_w_0()
                    .pl_4()
                    .child(setting_path_display(
                        "recording-folder-path",
                        path.as_deref(),
                        "Not selected",
                        "Choose a WAV output folder",
                        cx,
                    ))
                    .child(
                        Button::new("recording-folder")
                            .flex_shrink_0()
                            .icon(assets::IconName::FolderOpen)
                            .ghost()
                            .small()
                            .tooltip("Choose WAV output folder")
                            .accessibility_label("Choose WAV output folder")
                            .on_click(move |_, _, cx| {
                                let _ = choose_view
                                    .update(cx, |view, cx| view.choose_recording_folder(cx));
                            }),
                    )
                    .child(
                        Button::new("recording-folder-clear")
                            .flex_shrink_0()
                            .icon(assets::IconName::CircleX)
                            .ghost()
                            .small()
                            .tooltip("Clear WAV output folder")
                            .accessibility_label("Clear WAV output folder")
                            .disabled(path.is_none())
                            .on_click(move |_, _, cx| {
                                let _ = clear_view.update(cx, |view, cx| {
                                    view.config.recording.output_directory = None;
                                    view.save();
                                    cx.notify();
                                });
                            }),
                    )
            });
            let rom_view = view.clone();
            let rom_field = SettingField::render(move |_, _, cx| {
                let path = rom_view
                    .upgrade()
                    .and_then(|view| view.read(cx).config.general.ym2608_rhythm_rom.clone());
                let choose_view = rom_view.clone();
                let clear_view = rom_view.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .w_full()
                    .min_w_0()
                    .pl_4()
                    .child(setting_path_display(
                        "ym2608-rom-path",
                        path.as_deref(),
                        "Track / current directory",
                        "Search the track folder, then the current working directory",
                        cx,
                    ))
                    .child(
                        Button::new("ym2608-rom-choose")
                            .flex_shrink_0()
                            .icon(assets::IconName::FolderOpen)
                            .ghost()
                            .small()
                            .tooltip("Choose YM2608 rhythm ROM")
                            .accessibility_label("Choose YM2608 rhythm ROM")
                            .on_click(move |_, _, cx| {
                                let _ = choose_view.update(cx, |view, cx| view.choose_ym2608_rhythm_rom(cx));
                            }),
                    )
                    .child(
                        Button::new("ym2608-rom-clear")
                            .flex_shrink_0()
                            .icon(assets::IconName::CircleX)
                            .ghost()
                            .small()
                            .tooltip("Clear YM2608 rhythm ROM selection")
                            .accessibility_label("Clear YM2608 rhythm ROM selection")
                            .disabled(path.is_none())
                            .on_click(move |_, _, cx| {
                                let _ = clear_view.update(cx, |view, cx| {
                                    view.config.general.ym2608_rhythm_rom = None;
                                    view.save();
                                    cx.notify();
                                });
                            }),
                    )
            });
            let language_get = view.clone();
            let language_set = view.clone();
            let language_field = SettingField::dropdown(
                vec![
                    ("english".into(), "English".into()),
                    ("original".into(), "Original".into()),
                ],
                move |cx| match language_get
                    .upgrade()
                    .map(|view| view.read(cx).config.general.vgm_metadata_language)
                    .unwrap_or_default()
                {
                    MetadataLanguage::English => "english".into(),
                    MetadataLanguage::Original => "original".into(),
                },
                move |value, cx| {
                    let _ = language_set.update(cx, |view, cx| {
                        view.config.general.vgm_metadata_language = match value.as_ref() {
                            "original" => MetadataLanguage::Original,
                            _ => MetadataLanguage::English,
                        };
                        view.save();
                        cx.notify();
                    });
                },
            )
            .default_value("english");
            let update_get = view.clone();
            let update_set = view.clone();
            let update_field = SettingField::checkbox(
                move |cx| {
                    update_get
                        .upgrade()
                        .is_some_and(|view| view.read(cx).config.general.disable_update_check)
                },
                move |disabled, cx| {
                    let _ = update_set.update(cx, |view, cx| {
                        view.config.general.disable_update_check = disabled;
                        if disabled {
                            view.update_available = None;
                        }
                        view.save();
                        cx.notify();
                    });
                },
            )
            .default_value(false);
            let loop_get = view.clone();
            let loop_set = view.clone();
            let fade_get = view.clone();
            let fade_set = view.clone();
            let loop_field = SettingField::number_input(
                NumberFieldOptions {
                    min: 1.,
                    max: 99.,
                    step: 1.,
                },
                move |cx| {
                    loop_get
                        .upgrade()
                        .map_or(2., |view| view.read(cx).config.playback.loop_count as f64)
                },
                move |value, cx| {
                    let _ = loop_set.update(cx, |view, cx| {
                        view.config.playback.loop_count = value.round() as u32;
                        view.save();
                        view.sync_idle_duration(cx);
                        view.sync_idle_preview(cx);
                        cx.notify();
                    });
                },
            )
            .default_value(2.);
            let fade_field = SettingField::number_input(
                NumberFieldOptions {
                    min: 0.,
                    max: 600_000.,
                    step: 1.,
                },
                move |cx| {
                    fade_get.upgrade().map_or(2000., |view| {
                        view.read(cx).config.playback.fadeout_millis as f64
                    })
                },
                move |value, cx| {
                    let _ = fade_set.update(cx, |view, cx| {
                        view.config.playback.fadeout_millis = value.round() as u32;
                        view.save();
                        view.sync_idle_duration(cx);
                        view.sync_idle_preview(cx);
                        cx.notify();
                    });
                },
            )
            .default_value(2000.);
            let delay_get = view.clone();
            let delay_set = view.clone();
            let delay_field = SettingField::number_input(
                NumberFieldOptions {
                    min: 0.,
                    max: 600_000.,
                    step: 1.,
                },
                move |cx| {
                    delay_get.upgrade().map_or(0., |view| {
                        view.read(cx).config.playback.start_delay_millis as f64
                    })
                },
                move |value, cx| {
                    let _ = delay_set.update(cx, |view, cx| {
                        view.config.playback.start_delay_millis = value.round() as u32;
                        view.save();
                        view.sync_idle_preview(cx);
                        cx.notify();
                    });
                },
            )
            .default_value(0.);
            let output_get = view.clone();
            let output_set = view.clone();
            let output_sample_rates = sample_rate_options.clone();
            let output_field = SettingField::scrollable_dropdown(
                output_options.clone(),
                move |cx| {
                    output_get.upgrade().map_or_else(
                        || SYSTEM_DEFAULT_AUDIO_DEVICE.into(),
                        |view| {
                            view.read(cx)
                                .config
                                .audio_output_device
                                .clone()
                                .unwrap_or_else(|| SYSTEM_DEFAULT_AUDIO_DEVICE.into())
                                .into()
                        },
                    )
                },
                move |value, cx| {
                    let _ = output_set.update(cx, |view, cx| {
                        let device_id = (value.as_ref() != SYSTEM_DEFAULT_AUDIO_DEVICE)
                            .then(|| value.to_string());
                        if view.config.audio_output_device != device_id {
                            view.config.audio_sample_rate = None;
                            let rates = match playback::audio_sample_rates(device_id.as_deref()) {
                                Ok(rates) => rates,
                                Err(error) => {
                                    view.pending_errors.push(error_notification(
                                        "Audio sample rate error",
                                        format!("{error:#}"),
                                    ));
                                    Vec::new()
                                }
                            };
                            *output_sample_rates.borrow_mut() =
                                audio_sample_rate_options(&rates, None);
                        }
                        view.config.audio_output_device = device_id;
                        view.save();
                        cx.notify();
                    });
                },
            )
            .default_value(SYSTEM_DEFAULT_AUDIO_DEVICE)
            .max_w(px(280.));
            let sample_rate_get = view.clone();
            let sample_rate_set = view.clone();
            let sample_rate_field = SettingField::dropdown(
                sample_rate_options.borrow().clone(),
                move |cx| {
                    sample_rate_get.upgrade().map_or_else(
                        || DEVICE_DEFAULT_SAMPLE_RATE.into(),
                        |view| {
                            view.read(cx).config.audio_sample_rate.map_or_else(
                                || DEVICE_DEFAULT_SAMPLE_RATE.into(),
                                |rate| rate.to_string().into(),
                            )
                        },
                    )
                },
                move |value, cx| {
                    let _ = sample_rate_set.update(cx, |view, cx| {
                        let rate = if value.as_ref() == DEVICE_DEFAULT_SAMPLE_RATE {
                            None
                        } else {
                            value.as_ref().parse::<u32>().ok()
                        };
                        let available = playback::audio_sample_rates(
                            view.config.audio_output_device.as_deref(),
                        );
                        match (rate, available) {
                            (Some(rate), Ok(available)) if available.contains(&rate) => {
                                view.config.audio_sample_rate = Some(rate);
                            }
                            (None, _) => view.config.audio_sample_rate = None,
                            (Some(rate), Ok(_)) => {
                                view.config.audio_sample_rate = None;
                                view.pending_errors.push(error_notification(
                                    "Unsupported audio sample rate",
                                    format!(
                                        "{rate} Hz is not supported by the selected output device."
                                    ),
                                ));
                            }
                            (Some(_), Err(error)) => {
                                view.config.audio_sample_rate = None;
                                view.pending_errors.push(error_notification(
                                    "Audio sample rate error",
                                    format!("{error:#}"),
                                ));
                            }
                        }
                        view.save();
                        cx.notify();
                    });
                },
            )
            .default_value(DEVICE_DEFAULT_SAMPLE_RATE);
            let ay_get = view.clone();
            let ay_set = view.clone();
            let ay_field = SettingField::checkbox(
                move |cx| {
                    ay_get
                        .upgrade()
                        .is_some_and(|view| view.read(cx).config.vgm.ay8910_ym2149)
                },
                move |enabled, cx| {
                    let _ = ay_set.update(cx, |view, cx| {
                        view.config.vgm.ay8910_ym2149 = enabled;
                        view.save();
                        view.sync_idle_preview(cx);
                        cx.notify();
                    });
                },
            )
            .default_value(false);
            let notices_scroll = notices_scroll.clone();
            dialog.title("Settings").width(dialog_width).centered().child(
                div().h(settings_height).w_full().child(
                    Settings::new("nddrv-settings")
                        .sidebar_width(px(180.))
                        .sidebar_size_range(px(150.)..px(240.))
                        .page(
                            SettingPage::new("General")
                                .icon(assets::IconName::Settings)
                                .group(SettingGroup::new().items([
                                    SettingItem::new("VGM/XGM metadata language", language_field),
                                    SettingItem::new("YM2608 rhythm ROM", rom_field)
                                        .layout(Axis::Vertical),
                                    SettingItem::new("Disable update checks via GitHub Releases API", update_field),
                                ])),
                        )
                        .page(
                            SettingPage::new("Playback")
                                .icon(assets::IconName::Play)
                                .group(SettingGroup::new().items([
                                    SettingItem::new("Play count", loop_field),
                                    SettingItem::new("Fade out (ms)", fade_field),
                                    SettingItem::new("Start delay (ms)", delay_field),
                                ].into_iter().chain(cfg!(target_os = "linux").then(|| {
                                    SettingItem::new(
                                        "Show all audio devices",
                                        show_all_audio_devices_field(show_all_audio_devices.clone()),
                                    )
                                })).chain([
                                    SettingItem::new("Emulation audio device", output_field),
                                    SettingItem::new("Emulation sample rate", sample_rate_field),
                                ]))),
                        )
                        .page(
                            SettingPage::new("Recording")
                                .icon(assets::IconName::Mic)
                                .description("For NanoDrive recordings, playing tracks directly from its SD card instead of using NDDRV's recording feature may improve audio quality, especially for PCM.")
                                .group(SettingGroup::new().items([
                                    SettingItem::new(
                                        "Enable recording (experimental)",
                                        recording_field,
                                    ),
                                ].into_iter().chain(cfg!(target_os = "linux").then(|| {
                                    SettingItem::new(
                                        "Show all audio devices",
                                        show_all_audio_devices_field(show_all_audio_devices.clone()),
                                    )
                                })).chain([
                                    SettingItem::new("Input audio device", input_field),
                                    SettingItem::new("Input sample rate", input_rate_field),
                                    SettingItem::new("WAV output folder", folder_field)
                                        .layout(Axis::Vertical),
                                ]))),
                        )
                        .page(
                            SettingPage::new("VGM")
                                .icon(assets::IconName::Cpu)
                                .description("Changes apply to the next track. AY8910 uses native emulation unless YM2149 is selected; NanoDrive routes take priority.")
                                .group(SettingGroup::new().item(SettingItem::new(
                                    "Assign YM2149 to AY8910",
                                    ay_field,
                                ))),
                        )
                        .page(
                            SettingPage::new("Diagnostics")
                                .icon(assets::IconName::Info)
                                .resettable(false)
                                .description("Review the information before sharing. It may contain local paths and device identifiers. Nothing is sent automatically.")
                                .group(SettingGroup::new().item(SettingItem::render(
                                    move |_, _, cx| {
                                        let Some(view) = diagnostics_view.upgrade() else {
                                            return div().text_sm().child("Diagnostics unavailable");
                                        };
                                        let report = diagnostics::report(
                                            view.read(cx),
                                            cx,
                                            &diagnostic_outputs,
                                            &diagnostic_inputs,
                                        );
                                        let copy = report.clipboard_text();
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(super::properties::render_sections(&report, "diagnostic"))
                                            .child(
                                                div().flex().justify_end().child(
                                                    Button::new("copy-diagnostics")
                                                        .icon(assets::IconName::Copy)
                                                        .label("Copy diagnostics")
                                                        .on_click(move |_, _, cx| {
                                                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                                                        }),
                                                ),
                                            )
                                    },
                                ))),
                        )
                        .page(
                            SettingPage::new("Third-party notices")
                                .icon(assets::IconName::Info)
                                .resettable(false)
                                .group(SettingGroup::new().item(SettingItem::render(
                                    move |_, _, _| match notices::load() {
                                        Ok(notices) => {
                                            let scroll = notices_scroll.clone();
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_2()
                                                .child(
                                                    div().flex().justify_end().child(
                                                        Button::new("copy-third-party-notices")
                                                            .icon(assets::IconName::Copy)
                                                            .label("Copy notices")
                                                            .on_click(move |_, _, cx| {
                                                                cx.write_to_clipboard(ClipboardItem::new_string(notices.text.clone()));
                                                            }),
                                                    ),
                                                )
                                                .child(
                                                    div()
                                                        .flex()
                                                        .h(notices_height)
                                                        .min_w_0()
                                                        .child(
                                                            div()
                                                            .id("third-party-notices-horizontal")
                                                            .flex_1()
                                                            .min_w_0()
                                                            .h_full()
                                                            .overflow_x_scrollbar()
                                                            .child(
                                                                uniform_list("third-party-notices", notices.lines.len(), move |range, _, _| {
                                                                    range.map(|index| {
                                                                        div()
                                                                            .h(px(18.))
                                                                            .text_size(px(12.))
                                                                            .line_height(px(18.))
                                                                            .font_family("monospace")
                                                                            .whitespace_nowrap()
                                                                            .child(notices.lines[index].clone())
                                                                    }).collect::<Vec<_>>()
                                                                })
                                                                .track_scroll(&scroll)
                                                                .w(px(640.))
                                                                .h_full(),
                                                            ),
                                                        )
                                                        .child(scrollbar("third-party-notices-scrollbar", &scroll)),
                                                )
                                        }
                                        Err(error) => div().text_sm().child(format!("Unable to load third-party notices: {error}")),
                                    },
                                ))),
                        ),
                ),
            )
        });
    }
}

fn shortcut_section(title: &'static str, rows: &[(&'static str, &'static str)]) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .pb_1()
                .text_sm()
                .font_weight(HEADING_WEIGHT)
                .text_color(rgb(0x64eadc))
                .child(title),
        )
        .children(rows.iter().map(|(keys, description)| {
            div()
                .flex()
                .items_center()
                .gap_4()
                .py_1()
                .child(div().w(px(190.)).flex_shrink_0().child(shortcut_keys(keys)))
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .text_color(rgb(0xa6b6c3))
                        .child(*description),
                )
        }))
}

fn shortcut_keys(keys: &'static str) -> Div {
    let mut row = div().flex().items_center().gap(px(2.));
    for part in keys.split_inclusive(['+', '/']) {
        let part = part.trim();
        let (key, separator) = match part.strip_suffix('+') {
            Some(key) => (key.trim(), Some("+")),
            None => match part.strip_suffix('/') {
                Some(key) => (key.trim(), Some("/")),
                None => (part, None),
            },
        };
        let key = match key {
            "Left" => "←",
            "Right" => "→",
            "Up" => "↑",
            "Down" => "↓",
            key => key,
        };
        row = row.child(
            Kbd::label(key)
                .outline()
                .bg(rgb(0x20303f))
                .border_color(rgb(0x456372))
                .text_color(rgb(0xd3eeee)),
        );
        if let Some(separator) = separator {
            row = row.child(div().text_xs().text_color(rgb(0x82a8bb)).child(separator));
        }
    }
    row
}
