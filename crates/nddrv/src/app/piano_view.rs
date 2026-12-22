use gpui_kit::*;

use super::{
    ACCENT_COLOR, AppView, Button, ButtonVariants, Chip, Disableable, FluentBuilder, GainPart,
    HashSet, ScrollableElement, Slider, SliderValue, Tooltip, VolumeMode, channel_mute,
    error_notification, piano_channel_panel_height, piano_gain_panel_height,
    piano_gain_route_label, piano_route_label, piano_transition_ready, playback_progress,
    playback_time_parts, seek_target, visualizer,
};

fn toggle_channel_focus(current: Option<(u8, u8)>, channel: (u8, u8)) -> Option<(u8, u8)> {
    (current != Some(channel)).then_some(channel)
}

impl AppView {
    fn piano_channel_panel(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut rows = Vec::new();
        let mut chip_rows = 0;
        let mut channel_rows = 0;
        if let Some(sources) = self.piano_sources() {
            for source in sources {
                let Some((index, total)) = visualizer::tracked_chip(&source.chip) else {
                    continue;
                };
                let fm_count = channel_mute::fm_channels(&source.chip).unwrap_or(0);
                let mask_count = channel_mute::mask_channels(&source.chip).unwrap_or(0);
                let chip_id = visualizer::source_color_index(index, source.instance as u8);
                let title = format!(
                    "{} #{}{}",
                    source.display_name(),
                    source.instance as u8 + 1,
                    if source.visual_only {
                        " (visual only)"
                    } else {
                        ""
                    }
                );
                chip_rows += 1;
                rows.push(
                    div()
                        .flex()
                        .h(px(20.))
                        .flex_shrink_0()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .min_w_0()
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_xs()
                                .text_color(rgb(0xb9e9e7))
                                .child(title),
                        )
                        .when_some(piano_route_label(source), |row, (label, tooltip)| {
                            row.child(
                                div()
                                    .id(SharedString::from(format!("piano-route-{chip_id}")))
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .text_color(rgb(0xd0a76e))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(tooltip.clone()).build(window, cx)
                                    })
                                    .child(label),
                            )
                        }),
                );
                for channel in 0..total {
                    let group = if source.chip == Chip::Ymf271 {
                        self.piano_channel_mute().channel_group(
                            &source.chip,
                            source.instance,
                            channel,
                        )
                    } else {
                        None
                    };
                    if group.is_some_and(|mask| mask.trailing_zeros() != u32::from(channel)) {
                        continue;
                    }
                    let paired = if group.is_none() {
                        self.piano_channel_mute().paired_channel(
                            &source.chip,
                            source.instance,
                            channel,
                        )
                    } else {
                        None
                    };
                    if paired.is_some_and(|other| other < channel) {
                        continue;
                    }
                    let colors = if let Some(mask) = group {
                        (0..total)
                            .filter(|&channel| mask & (1_u64 << channel) != 0)
                            .collect::<Vec<_>>()
                    } else if let Some(other) = paired {
                        vec![channel, other]
                    } else {
                        vec![channel]
                    };
                    let mut swatches = Vec::new();
                    for &color_channel in
                        colors
                            .iter()
                            .take(if group.is_some() { 1 } else { colors.len() })
                    {
                        if (source.chip == Chip::Vsu && color_channel == 5)
                            || (source.chip == Chip::GbDmg && color_channel == 3)
                            || (source.chip == Chip::NesApu
                                && (color_channel == 3 || color_channel == 4))
                        {
                            continue;
                        }
                        let focused = self.roll_focused_channel == Some((chip_id, color_channel));
                        let dimmed = self.roll_focused_channel.is_some() && !focused;
                        let color = visualizer::channel_color(chip_id, color_channel);
                        swatches.push(
                            Button::new(format!("piano-focus-{chip_id}-{color_channel}"))
                                .w(px(25.))
                                .h(px(25.))
                                .flex_shrink_0()
                                .p_0()
                                .tooltip(if focused {
                                    "Clear channel focus"
                                } else {
                                    "Focus channel"
                                })
                                .accessibility_label(format!(
                                    "Focus {} instance {} channel {} notes",
                                    source.display_name(),
                                    source.instance as u8 + 1,
                                    color_channel + 1
                                ))
                                .toggled(focused)
                                .child(div().size(px(16.)).rounded_none().bg(rgba(if dimmed {
                                    (color & 0xffffff00) | 0x55
                                } else {
                                    color
                                })))
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.roll_focused_channel = toggle_channel_focus(
                                        view.roll_focused_channel,
                                        (chip_id, color_channel),
                                    );
                                    cx.notify();
                                })),
                        );
                    }
                    let label = if (source.chip == Chip::Sn76489 && channel == 3)
                        || (source.chip == Chip::Vsu && channel == 5)
                        || (source.chip == Chip::GbDmg && channel == 3)
                        || (source.chip == Chip::NesApu && channel == 3)
                    {
                        "Noise".to_string()
                    } else if source.chip == Chip::Ymf271 {
                        let slots = colors
                            .iter()
                            .map(|channel| (channel + 1).to_string())
                            .collect::<Vec<_>>()
                            .join("+");
                        format!("Slot {slots}")
                    } else if matches!(source.chip, Chip::Sn76489 | Chip::Ay8910) {
                        format!("Tone {}", channel + 1)
                    } else if source.chip == Chip::NesApu && channel == 4 {
                        "DMC".to_string()
                    } else if source.chip == Chip::NesApu && channel == 5 {
                        "FDS".to_string()
                    } else if fm_count == 0 {
                        format!("Channel {}", channel + 1)
                    } else if channel >= fm_count {
                        format!("SSG {}", channel - fm_count + 1)
                    } else if let Some(other) = paired {
                        format!("FM {}+{}", channel + 1, other + 1)
                    } else {
                        format!("FM {}", channel + 1)
                    };
                    channel_rows += 1;
                    let no_swatch = swatches.is_empty();
                    let mut row = div()
                        .flex()
                        .h(px(25.))
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .when(no_swatch, |row| {
                            row.child(
                                div()
                                    .size(px(25.))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        div().size(px(16.)).border_1().border_color(rgb(0x284452)),
                                    ),
                            )
                        })
                        .children(swatches)
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "piano-channel-label-{chip_id}-{channel}"
                                )))
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_xs()
                                .text_color(rgb(0x82a8bb))
                                .tooltip({
                                    let label = label.clone();
                                    move |window, cx| Tooltip::new(label.clone()).build(window, cx)
                                })
                                .child(label.clone()),
                        );
                    if channel < mask_count {
                        let chip = source.chip.clone();
                        let instance = source.instance;
                        let muted = self.piano_channel_mute().is_muted(&chip, instance, channel);
                        let soloed = self
                            .piano_channel_mute()
                            .is_soloed(&chip, instance, channel);
                        let rhythm = self
                            .piano_channel_mute()
                            .rhythm_channel(&chip, instance, channel);
                        let solo_chip = chip.clone();
                        let channel_name = if channel < fm_count && source.chip != Chip::Ymf271 {
                            if let Some(other) = paired {
                                format!("FM {} and {}", channel + 1, other + 1)
                            } else {
                                format!("FM {}", channel + 1)
                            }
                        } else {
                            label.clone()
                        };
                        row = row
                            .child(
                                Button::new(format!("piano-mute-{chip_id}-{channel}"))
                                    .icon(assets::IconName::VolumeX)
                                    .w(px(25.))
                                    .h(px(25.))
                                    .flex_shrink_0()
                                    .p_0()
                                    .tooltip(if matches!(source.chip, Chip::Vsu | Chip::Huc6280 | Chip::Pokey | Chip::GbDmg | Chip::NesApu) {
                                        "Toggle channel mute (effective on newly generated audio)"
                                    } else if rhythm {
                                        "Rhythm mode is not controlled by channel mute or solo"
                                    } else {
                                        if channel < fm_count {
                                            "Toggle channel mute (effective on the next key-on)"
                                        } else {
                                            "Toggle channel mute (effective on the next volume write)"
                                        }
                                    })
                                    .accessibility_label(format!(
                                        "{} instance {} {} mute",
                                        source.display_name(),
                                        instance as u8 + 1,
                                        channel_name
                                    ))
                                    .when(muted, |button| button.primary())
                                    .toggled(muted)
                                    .disabled(rhythm || self.player.is_seeking())
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        if view.player.is_seeking() {
                                            return;
                                        }
                                        let state = view.piano_channel_mute();
                                        let muted = state.is_muted(&chip, instance, channel);
                                        if !state.set_muted(&chip, instance, channel, !muted) {
                                            view.pending_errors.push(error_notification(
                                                "Channel mute error",
                                                "Invalid channel",
                                            ));
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(format!("piano-solo-{chip_id}-{channel}"))
                                    .icon(assets::IconName::Headphones)
                                    .w(px(25.))
                                    .h(px(25.))
                                    .flex_shrink_0()
                                    .p_0()
                                    .tooltip(if matches!(source.chip, Chip::Vsu | Chip::Huc6280 | Chip::Pokey | Chip::GbDmg | Chip::NesApu) {
                                        "Toggle channel solo (effective on newly generated audio)"
                                    } else if rhythm {
                                        "Rhythm mode is not controlled by channel mute or solo"
                                    } else {
                                        if channel < fm_count {
                                            "Toggle channel solo (effective on the next key-on)"
                                        } else {
                                            "Toggle channel solo (effective on the next volume write)"
                                        }
                                    })
                                    .accessibility_label(format!(
                                        "{} instance {} {} solo",
                                        source.display_name(),
                                        instance as u8 + 1,
                                        channel_name
                                    ))
                                    .when(soloed, |button| button.primary())
                                    .toggled(soloed)
                                    .disabled(rhythm || self.player.is_seeking())
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        if view.player.is_seeking() {
                                            return;
                                        }
                                        let state = view.piano_channel_mute();
                                        let soloed = state.is_soloed(&solo_chip, instance, channel);
                                        if !state.set_soloed(&solo_chip, instance, channel, !soloed)
                                        {
                                            view.pending_errors.push(error_notification(
                                                "Channel solo error",
                                                "Invalid channel",
                                            ));
                                        }
                                        cx.notify();
                                    })),
                            )
                            .when(rhythm, |row| {
                                row.child(div().text_xs().text_color(rgb(0xd0a76e)).child("Rhythm"))
                            });
                    }
                    rows.push(row);
                }
            }
        }
        let empty = if self.playing.is_none() && self.config.playlist.is_empty() {
            "Add a track to view channels"
        } else if self.idle_preview_error.is_some() {
            "Channel preview unavailable"
        } else if self.piano_sources().is_none() {
            "Preparing channel controls..."
        } else {
            "No tracked channels"
        };
        let height = piano_channel_panel_height(chip_rows, channel_rows);
        div()
            .id("piano-channels")
            .w_full()
            .h(px(height))
            .flex_shrink(1.)
            .min_h_0()
            .overflow_hidden()
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(0x284452))
            .bg(rgba(0x0b1623ed))
            .child(
                div()
                    .id("piano-channels-scroll")
                    .size_full()
                    .overflow_y_scrollbar()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .h(px(20.))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0x64eadc))
                            .child("CHANNELS"),
                    )
                    .when(rows.is_empty(), |panel| {
                        panel.child(
                            div()
                                .h(px(20.))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgb(0x82a8bb))
                                .child(empty),
                        )
                    })
                    .children(rows),
            )
    }

    fn piano_gain_panel(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut rows = Vec::new();
        let mut chip_rows = 0;
        let mut slider_rows = 0;
        let mut seen = HashSet::new();
        if let Some(sources) = self.piano_sources() {
            for source in sources {
                if source.visual_only {
                    continue;
                }
                if !seen.insert(source.chip.clone()) {
                    continue;
                }
                let software = sources.iter().any(|other| {
                    other.chip == source.chip && !other.hardware && !other.visual_only
                });
                let mut names = Vec::new();
                for other in sources
                    .iter()
                    .filter(|other| other.chip == source.chip && !other.visual_only)
                {
                    if !names.contains(&other.display_name()) {
                        names.push(other.display_name());
                    }
                }
                let name = names.join(" / ");
                chip_rows += 1;
                rows.push(
                    div()
                        .flex()
                        .h(px(20.))
                        .flex_shrink_0()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(rgb(0xb9e9e7))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(name.clone()),
                        )
                        .when_some(
                            piano_gain_route_label(&source.chip, sources),
                            |row, (label, tooltip)| {
                                row.child(
                                    div()
                                        .id(SharedString::from(format!("gain-route-{name}")))
                                        .flex_shrink_0()
                                        .text_color(rgb(0xd0a76e))
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(tooltip.clone()).build(window, cx)
                                        })
                                        .child(label),
                                )
                            },
                        ),
                );
                if !software {
                    continue;
                }
                for &(part, label) in GainPart::controls(&source.chip) {
                    if let Some(control) = self.gain_controls.get(&(source.chip.clone(), part)) {
                        slider_rows += 1;
                        let value = match control.slider.read(cx).value() {
                            SliderValue::Single(value) => value,
                            SliderValue::Range(_, _) => {
                                unreachable!("chip gain is a single slider")
                            }
                        };
                        rows.push(
                            div()
                                .flex()
                                .h(px(24.))
                                .flex_shrink_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .w(px(78.))
                                        .text_xs()
                                        .text_color(rgb(0x82a8bb))
                                        .child(label),
                                )
                                .child(
                                    Slider::new(&control.slider)
                                        .accessibility_label(format!("{name} {label} gain"))
                                        .bg(rgb(ACCENT_COLOR))
                                        .flex_1(),
                                )
                                .child(
                                    div()
                                        .w(px(38.))
                                        .text_right()
                                        .text_xs()
                                        .text_color(rgb(0xd3eeee))
                                        .child(format!("{value:.0}%")),
                                ),
                        );
                    }
                }
            }
        }
        let empty = if self.playing.is_none() && self.config.playlist.is_empty() {
            "Add a track to adjust chip gains"
        } else if self.idle_preview_error.is_some() {
            "Chip preview unavailable"
        } else if self.piano_sources().is_none() {
            "Preparing chip controls..."
        } else {
            "No playable chip outputs"
        };
        let height = piano_gain_panel_height(chip_rows, slider_rows);
        div()
            .id("piano-chip-gains")
            .w_full()
            .h(px(height))
            .max_h(relative(0.45))
            .flex_shrink_0()
            .overflow_hidden()
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(0x284452))
            .bg(rgba(0x0b1623ed))
            .child(
                div()
                    .id("piano-chip-gains-scroll")
                    .size_full()
                    .overflow_y_scrollbar()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .h(px(20.))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0x64eadc))
                            .child("CHIP GAIN"),
                    )
                    .when(rows.is_empty(), |panel| {
                        panel.child(
                            div()
                                .h(px(20.))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgb(0x82a8bb))
                                .child(empty),
                        )
                    })
                    .children(rows),
            )
    }

    fn piano_master_volume_panel(&self, cx: &Context<Self>) -> impl IntoElement {
        let volume_mode = if self.playing.is_some() {
            self.displayed_volume_mode
        } else {
            VolumeMode::Master
        };
        let (mode_label, accessibility_label) = match volume_mode {
            VolumeMode::Master => ("Master", "Master volume"),
            VolumeMode::SoftwareOnly => {
                ("Software (ND fixed)", "Software volume (NanoDrive fixed)")
            }
            VolumeMode::Preparing => ("Checking ND", "Checking NanoDrive volume"),
        };
        let value = match self.volume.read(cx).value() {
            SliderValue::Single(value) => value,
            SliderValue::Range(_, _) => unreachable!("master volume is a single slider"),
        };
        div()
            .id("piano-master-volume")
            .w_full()
            .h(px(78.))
            .flex_shrink_0()
            .overflow_hidden()
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(0x284452))
            .bg(rgba(0x0b1623ed))
            .child(
                div()
                    .size_full()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .h(px(20.))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0x64eadc))
                            .child("MASTER VOLUME"),
                    )
                    .child(
                        div()
                            .flex()
                            .h(px(24.))
                            .flex_shrink_0()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .w(px(78.))
                                    .text_xs()
                                    .text_color(rgb(0x82a8bb))
                                    .child(mode_label),
                            )
                            .child(
                                Slider::new(&self.volume)
                                    .accessibility_label(accessibility_label)
                                    .bg(rgb(ACCENT_COLOR))
                                    .flex_1(),
                            )
                            .child(
                                div()
                                    .w(px(38.))
                                    .text_right()
                                    .text_xs()
                                    .text_color(rgb(0xd3eeee))
                                    .child(format!("{value:.0}%")),
                            ),
                    ),
            )
    }

    pub(super) fn piano_page(
        &mut self,
        container: Div,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if let Some((focused_source, focused_channel)) = self.roll_focused_channel
            && let Some(sources) = self.piano_sources()
            && !sources.iter().any(|source| {
                visualizer::tracked_chip(&source.chip).is_some_and(|(chip, channels)| {
                    visualizer::source_color_index(chip, source.instance as u8) == focused_source
                        && focused_channel < channels
                })
            })
        {
            self.roll_focused_channel = None;
        }
        let seek_total = self.seekable_total();
        if self.seek_drag_generation != Some(self.player.generation()) {
            self.seek_drag_generation = None;
        }
        let seek_control = seek_total.map(|total| {
            if self.seek_drag_generation.is_none()
                && !self.player.is_seeking()
                && let Some(progress) = self.player.playback_fraction(total)
                && self.seek_slider.read(cx).value() != SliderValue::Single(progress)
            {
                self.seek_slider
                    .update(cx, |slider, cx| slider.set_value(progress, window, cx));
            }
            let value = self.seek_slider.read(cx).value().end();
            div()
                .relative()
                .w_full()
                .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                    if view.seek_by_key(event, window, cx) {
                        cx.stop_propagation();
                    }
                }))
                .child(
                    Slider::new(&self.seek_slider)
                        .w_full()
                        .accessibility_label("Seek playback position"),
                )
                .when(self.seek_drag_generation.is_some(), |bar| {
                    let target = seek_target(value, total);
                    let seconds = u64::from(target) / u64::from(soundlog::vgm::VGM_SAMPLE_RATE);
                    bar.child(
                        div()
                            .absolute()
                            .left(relative(value.clamp(0.0, 1.0)))
                            .top(px(24.))
                            .ml(px(-32.))
                            .w(px(64.))
                            .rounded_sm()
                            .bg(rgb(0x102536))
                            .text_center()
                            .text_xs()
                            .text_color(rgb(0xe4ffff))
                            .child(playback_time_parts(seconds, None).0),
                    )
                })
                .into_any_element()
        });
        let snapshot = if self.playing.is_some() {
            self.player
                .visual_snapshot_with_preview(self.roll_mode, self.transition_preview.as_ref())
                .map_err(|error| error.to_string())
        } else if let Some(error) = &self.idle_preview_error {
            Err(format!("piano roll preview: {error}"))
        } else if let Some(preview) = self.current_idle_preview() {
            preview
                .visual_snapshot(self.roll_mode)
                .map_err(|error| error.to_string())
        } else {
            Ok(visualizer::Snapshot::default())
        };
        if self.piano_transition_pending
            && piano_transition_ready(
                snapshot.as_ref().map_err(|_| ()),
                self.roll_mode,
                self.gain_sources.is_some() || self.gain_sources_failed,
                self.piano_title_pending,
            )
        {
            self.piano_transition_pending = false;
        }
        let transitioning = self.playing.is_some() && self.piano_transition_pending;
        if transitioning && self.paused {
            window.request_animation_frame();
        }
        let snapshot = if transitioning {
            Ok(visualizer::Snapshot::default())
        } else {
            snapshot
        };
        if self.playing.is_some()
            && !self.paused
            && snapshot
                .as_ref()
                .is_ok_and(|snapshot| snapshot.spectrum.is_some())
        {
            window.request_animation_frame();
        }
        if self.player.is_seeking()
            || (self.paused || self.playing.is_none())
                && snapshot.as_ref().is_ok_and(|snapshot| snapshot.scanning)
        {
            window.request_animation_frame();
        }
        container.child(
            div().relative().flex().size_full().child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(visualizer::view(
                        self.piano_title(),
                        self.piano_artist(),
                        visualizer::ViewPlayback {
                            playing: self.playing.is_some(),
                            previewing: self.playing.is_none() && !self.config.playlist.is_empty(),
                            paused: self.paused,
                            seek_progress: self.player.seek_progress(),
                            time: playback_time_parts(self.elapsed, self.duration_estimate.total),
                            progress: playback_progress(self.elapsed, self.duration_estimate.total),
                        },
                        self.roll_mode,
                        self.roll_focused_channel,
                        snapshot,
                        self.playback_buttons(cx),
                        seek_control,
                    ))
                    .child(
                        div()
                            .absolute()
                            .bottom(px(16.))
                            .right(px(28.))
                            .flex()
                            .gap_2()
                            .child(
                                Button::new("piano-incoming")
                                    .label("Incoming")
                                    .when(
                                        self.roll_mode == visualizer::RollMode::Incoming,
                                        |button| button.primary(),
                                    )
                                    .toggled(self.roll_mode == visualizer::RollMode::Incoming)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.roll_mode = visualizer::RollMode::Incoming;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("piano-trail")
                                    .label("Trail")
                                    .when(self.roll_mode == visualizer::RollMode::Trail, |button| {
                                        button.primary()
                                    })
                                    .toggled(self.roll_mode == visualizer::RollMode::Trail)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.roll_mode = visualizer::RollMode::Trail;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(24.))
                            .right(px(28.))
                            .bottom(px(64.))
                            .w(px(260.))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .when(!transitioning, |panel| {
                                panel
                                    .child(self.piano_master_volume_panel(cx))
                                    .child(self.piano_gain_panel(cx))
                                    .child(self.piano_channel_panel(cx))
                            }),
                    ),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::toggle_channel_focus;

    #[test]
    fn channel_focus_switches_and_toggles_off() {
        let first = (2, 1);
        let second = (2, 3);
        assert_eq!(toggle_channel_focus(None, first), Some(first));
        assert_eq!(toggle_channel_focus(Some(first), second), Some(second));
        assert_eq!(toggle_channel_focus(Some(second), second), None);
    }
}
