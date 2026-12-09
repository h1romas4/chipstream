use gpui_kit::component::progress::Progress;
use gpui_kit::*;

use super::{
    ACCENT_COLOR, ARTWORK_BACKGROUND_COLOR, AppView, Bubble, BubbleContent, Button, ButtonVariants,
    ChipTag, ContextMenuExt, DetailsSelection, Disableable, Duration, ElementExt, FluentBuilder,
    Icon, Input, InputToken, ListKey, MetadataLanguage, MusicListRow, PathBuf, PopupMenuItem,
    Range, ScanOrigin, ScrollableElement, Sizable, Slider, Tooltip, Track, TrackMetadata,
    VolumeMode, artwork, chip_colors, chip_tag, copy_path_menu_item, h_resizable, inclusive_range,
    library, list_cursor_index, list_key, music_format, planned_routing_labels,
    playback_level_meter, playback_routing_labels, playback_state_label, playback_time_label,
    resizable_panel, routing, scrollbar, search_suggestion_kind, search_suggestion_label,
    select_for_context, select_item, select_range, single_queue_selection, system_tag, track_title,
    unsupported_chips_with_plan,
};

impl AppView {
    fn search_input(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let suggestions = self.chip_suggestions(window, cx).map(|(_, chips)| chips);
        let query = self.query.clone();
        let has_query = !self.query.read(cx).value().is_empty();
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                let Some((_, chips)) = view.chip_suggestions(window, cx) else {
                    return;
                };
                match event.keystroke.key.as_str() {
                    "down" => {
                        view.suggestion_index = (view.suggestion_index + 1).min(chips.len() - 1);
                        cx.stop_propagation();
                    }
                    "up" => {
                        view.suggestion_index = view.suggestion_index.saturating_sub(1);
                        cx.stop_propagation();
                    }
                    "escape" => {
                        view.suggestions_hidden = true;
                        cx.stop_propagation();
                    }
                    _ => return,
                }
                cx.notify();
            }))
            .child(
                Input::new(&self.query)
                    .suffix(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(has_query, move |row| {
                                row.child(
                                    Button::new("clear-search")
                                        .icon(assets::IconName::X)
                                        .text()
                                        .xsmall()
                                        .tab_stop(false)
                                        .accessibility_label("Clear search")
                                        .on_click(move |_, window, cx| {
                                            query.update(cx, |query, cx| {
                                                query.clean(window, cx);
                                                query.focus(window, cx);
                                            });
                                        }),
                                )
                            })
                            .child(
                                Button::new("advanced-search")
                                    .icon(assets::IconName::SlidersHorizontal)
                                    .text()
                                    .xsmall()
                                    .tab_stop(false)
                                    .tooltip("Advanced search")
                                    .accessibility_label("Advanced search")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.open_advanced_search(window, cx)
                                    })),
                            ),
                    )
                    .token(|token, _, _| {
                        let id = token.token().id();
                        let ymfm = ChipTag::is_ymfm_name(id.as_ref());
                        let format = matches!(
                            id.as_ref(),
                            "MDX" | "VGM" | "XGM" | "S98" | "NanoDrive" | "Advanced"
                        );
                        let system = id.starts_with(library::SYSTEM_SEARCH_TAG_PREFIX);
                        let (background, foreground) = if system {
                            (0x3e2f24, 0xe0c3a0)
                        } else if format {
                            (0x4a606d, 0xe7f1f3)
                        } else {
                            chip_colors(ymfm)
                        };
                        div().max_w(token.available_width()).pr(px(4.)).child(
                            InputToken::new(token).when(!token.is_selected(), |tag| {
                                tag.bg(rgb(background))
                                    .text_color(rgb(foreground))
                                    .border_color(rgb(if format || ymfm || system {
                                        background
                                    } else {
                                        0xb77ad4
                                    }))
                            }),
                        )
                    }),
            )
            .when_some(self.advanced_search_progress.as_ref(), |input, progress| {
                let completed = progress.displayed;
                let total = progress.total;
                input.child(
                    div()
                        .pt_1()
                        .child(
                            Progress::new("advanced-search-progress")
                                .xsmall()
                                .color(rgb(ACCENT_COLOR))
                                .loading(completed == 0)
                                .value(completed as f32 * 100. / total as f32)
                                .accessibility_label(format!(
                                    "Searching files: {completed} of {total}"
                                )),
                        )
                        .child(
                            div()
                                .text_xs()
                                .child(format!("Searching {completed}/{total}")),
                        ),
                )
            })
            .when_some(suggestions, |input, chips| {
                input.child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .p_1()
                        .rounded_md()
                        .bg(rgb(0x202c38))
                        .border_1()
                        .border_color(rgb(0x485969))
                        .children(chips.into_iter().enumerate().map(|(index, chip)| {
                            let label = search_suggestion_label(&chip).to_owned();
                            let kind = search_suggestion_kind(&chip);
                            let suggestion = chip;
                            div()
                                .id(SharedString::from(format!("search-suggestion-{index}")))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .px_2()
                                .py_1()
                                .rounded_sm()
                                .cursor_pointer()
                                .when(index == self.suggestion_index, |row| row.bg(rgb(0x39495a)))
                                .hover(|style| style.bg(rgb(0x39495a)))
                                .child(div().min_w_0().text_ellipsis().child(label))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(rgb(0xa6b6c3))
                                        .child(kind),
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.accept_chip(suggestion.clone(), window, cx);
                                    }),
                                )
                        })),
                )
            })
    }

    fn track_details(&self) -> impl IntoElement {
        let path = self.details_path.as_ref();
        let track = path.and_then(|path| {
            self.track_by_path
                .get(path)
                .map(|&index| &self.tracks[index])
                .or_else(|| self.playlist_tracks.get(path))
        });
        let metadata =
            track.map(|track| track.metadata_for(self.config.general.vgm_metadata_language));
        let system_name = track
            .map(|track| track.metadata_for(MetadataLanguage::English))
            .and_then(|metadata| metadata.system_name.as_deref())
            .map(str::trim)
            .filter(|system| !system.is_empty())
            .map(str::to_owned);
        let title = path.map(|path| {
            metadata
                .and_then(|metadata| metadata.title.clone())
                .unwrap_or_else(|| {
                    path.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                })
        });
        let mut fields = Vec::new();
        if let Some(title) = title {
            fields.push(("Track", title));
        }
        if let Some(metadata) = metadata {
            for (name, value) in [
                ("Game", &metadata.album),
                ("Composer", &metadata.artist),
                ("Notes", &metadata.comment),
            ] {
                if let Some(value) = value.as_ref().filter(|value| !value.trim().is_empty()) {
                    fields.push((name, value.clone()));
                }
            }
        }
        let artwork = self.details_artwork.clone();
        let loading = self.details_artwork_loading;
        div()
            .flex()
            .flex_col()
            .h(relative(0.4))
            .min_h(px(80.))
            .max_h(px(260.))
            .flex_shrink_0()
            .min_w_0()
            .gap_1()
            .border_t_1()
            .border_color(rgb(0x303b45))
            .pt_2()
            .child(div().text_sm().child("TRACK INFO"))
            .child(
                div()
                    .id("track-details")
                    .overflow_y_scrollbar()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_start()
                            .gap(px(16.))
                            .min_w_0()
                            .when(path.is_some(), |row| {
                                row.child(
                                    div()
                                        .w(px(artwork::ARTWORK_SIZE))
                                        .max_w(relative(1.))
                                        .aspect_square()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(rgb(ARTWORK_BACKGROUND_COLOR))
                                        .when_some(artwork, |node, artwork| {
                                            node.child(
                                                img(artwork)
                                                    .id("track-artwork")
                                                    .w_full()
                                                    .h_full()
                                                    .with_fallback(|| {
                                                        div()
                                                            .text_xs()
                                                            .child("Image error")
                                                            .into_any_element()
                                                    }),
                                            )
                                        })
                                        .when(self.details_artwork.is_none(), |node| {
                                            node.child(
                                                div().text_xs().text_color(rgb(0xa6b6c3)).child(
                                                    if loading {
                                                        "Loading..."
                                                    } else if self.details_artwork_error {
                                                        "Image error"
                                                    } else {
                                                        "No image"
                                                    },
                                                ),
                                            )
                                        }),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w(px(120.))
                                    .gap_1()
                                    .when(path.is_none(), |node| {
                                        node.child(
                                            div()
                                                .text_sm()
                                                .text_color(rgb(0xa6b6c3))
                                                .child("Select a track"),
                                        )
                                    })
                                    .children(fields.into_iter().map(|(name, value)| {
                                        div()
                                            .flex()
                                            .flex_col()
                                            .min_w_0()
                                            .text_sm()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(0xa6b6c3))
                                                    .child(name),
                                            )
                                            .child(div().whitespace_normal().child(value))
                                    }))
                                    .when_some(
                                        track.filter(|track| !track.chips.is_empty()),
                                        |node, track| {
                                            node.child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .min_w_0()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(rgb(0xa6b6c3))
                                                            .child("Chips"),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .flex_wrap()
                                                            .gap_1()
                                                            .children(
                                                                track.chips.iter().map(|chip| {
                                                                    chip_tag(chip, false)
                                                                }),
                                                            )
                                                            .when_some(
                                                                system_name,
                                                                |row, system_name| {
                                                                    row.child(system_tag(
                                                                        system_name,
                                                                    ))
                                                                },
                                                            ),
                                                    ),
                                            )
                                        },
                                    ),
                            ),
                    ),
            )
    }

    fn transport(&self, cx: &mut Context<Self>) -> Div {
        let active = self.playing.is_some();
        let volume_mode = if active {
            self.displayed_volume_mode
        } else {
            VolumeMode::Master
        };
        let volume_label = match volume_mode {
            VolumeMode::Master => "Master volume",
            VolumeMode::SoftwareOnly => "Software volume (NanoDrive fixed)",
            VolumeMode::Preparing => "Checking NanoDrive volume",
        };
        let state = playback_state_label(active, self.paused, self.waiting_for_start);
        let title = self.piano_title();
        let routes = if active {
            match self.player.gain_sources() {
                Ok(Some(sources)) => playback_routing_labels(&sources),
                Ok(None) | Err(_) => None,
            }
        } else {
            self.config.playlist.first().and_then(|path| {
                self.track_by_path
                    .get(path)
                    .map(|&index| &self.tracks[index])
                    .or_else(|| self.playlist_tracks.get(path))
                    .and_then(|track| {
                        planned_routing_labels(
                            &track.chips,
                            &routing::RoutingPlan::new(self.routing.connections(), self.config.vgm),
                            &self.config.routing.devices,
                            &self.device_status,
                        )
                    })
            })
        }
        .unwrap_or_else(|| vec!["--".to_owned()]);
        let title_width = self
            .measured_title
            .as_ref()
            .filter(|(measured, _)| measured == &title)
            .map(|(_, width)| *width)
            .unwrap_or(px(0.));
        let distance = (title_width - self.title_viewport_width).as_f32().max(0.);
        let view = cx.weak_entity();
        let title_for_measure = title.clone();
        let title_element = div()
            .relative()
            .flex_shrink_0()
            .whitespace_nowrap()
            .child(title.clone())
            .on_prepaint(move |bounds, window, cx| {
                let width = bounds.size.width;
                let changed = view.upgrade().is_some_and(|view| {
                    view.read(cx)
                        .measured_title
                        .as_ref()
                        .is_none_or(|(text, old)| text != &title_for_measure || *old != width)
                });
                if changed {
                    window.defer(cx, move |_, cx| {
                        let _ = view.update(cx, |view, cx| {
                            if view.piano_title() == title_for_measure {
                                view.measured_title = Some((title_for_measure, width));
                                cx.notify();
                            }
                        });
                    });
                }
            });
        let title_element = if distance > 0. && self.title_viewport_width > px(0.) {
            let travel_seconds = distance / 30.;
            let duration = Duration::from_secs_f32(2. * travel_seconds + 2.);
            title_element
                .with_animation(
                    SharedString::from(format!("now-playing-{title}")),
                    Animation::new(duration).repeat(),
                    move |element, progress| {
                        let elapsed = progress * duration.as_secs_f32();
                        let offset = if elapsed < 1. {
                            0.
                        } else if elapsed < 1. + travel_seconds {
                            (elapsed - 1.) * 30.
                        } else if elapsed < 2. + travel_seconds {
                            distance
                        } else {
                            (distance - (elapsed - 2. - travel_seconds) * 30.).max(0.)
                        };
                        element.left(px(-offset))
                    },
                )
                .into_any_element()
        } else {
            title_element.into_any_element()
        };
        let view = cx.weak_entity();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x30414d))
            .bg(rgb(0x1b2933))
            .child(
                div()
                    .id("now-playing-title")
                    .relative()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .overflow_hidden()
                    .text_base()
                    .tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
                    .on_prepaint(move |bounds, window, cx| {
                        let width = bounds.size.width;
                        if view
                            .upgrade()
                            .is_some_and(|view| view.read(cx).title_viewport_width != width)
                        {
                            window.defer(cx, move |_, cx| {
                                let _ = view.update(cx, |view, cx| {
                                    if view.title_viewport_width != width {
                                        view.title_viewport_width = width;
                                        cx.notify();
                                    }
                                });
                            });
                        }
                    })
                    .child(title_element),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().text_2xl().font_weight(FontWeight::SEMIBOLD).child(
                        playback_time_label(self.elapsed, self.duration_estimate.total),
                    ))
                    .child(
                        div()
                            .text_sm()
                            .text_color(if active && !self.paused {
                                rgb(0x81d88a)
                            } else {
                                rgb(0xa6b6c3)
                            })
                            .child(state),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(self.playback_buttons(cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .min_w(px(95.))
                            .child(gpui_kit::component::Icon::from(assets::IconName::Volume2))
                            .child(div().text_xs().child(match volume_mode {
                                VolumeMode::Master => "Master",
                                VolumeMode::SoftwareOnly => "Software (ND fixed)",
                                VolumeMode::Preparing => "Checking ND",
                            }))
                            .child(
                                Slider::new(&self.volume)
                                    .accessibility_label(volume_label)
                                    .bg(rgb(ACCENT_COLOR))
                                    .w_full(),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .mt_1()
                    .child(div().text_sm().child("Routing"))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .children(routes.into_iter().map(|label| {
                                div()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(rgb(0x39434b))
                                    .text_sm()
                                    .text_color(rgb(0xd0d8dd))
                                    .child(label)
                            })),
                    ),
            )
    }

    fn directory_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        range
            .map(|index| {
                let entry = &self.directories[self.visible_directories[index]];
                let path = entry.path.clone();
                let selected = self.selected_directory.as_ref() == Some(&path);
                let expanded = self
                    .expanded_directories
                    .get(&entry.root)
                    .is_some_and(|paths| paths.contains(&path));
                let name = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .into_owned();
                let tooltip = path.display().to_string();
                let root = entry.root.clone();
                div()
                    .id(SharedString::from(format!("directory-row-{index}")))
                    .w_full()
                    .h(px(32.))
                    .pl(px(4. + (entry.depth.min(12) * 14) as f32))
                    .pr_1()
                    .flex()
                    .items_center()
                    .rounded_sm()
                    .when(selected, |row| row.bg(rgb(0x304755)))
                    .hover(|style| style.bg(rgb(0x293a47)))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.collapsed_albums.clear();
                        view.pending_music_all_albums_collapsed = None;
                        view.config.music_all_albums_collapsed = false;
                        view.select_library_directory(Some(path.clone()), cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .id(SharedString::from(format!("directory-expand-{index}")))
                            .w(px(20.))
                            .flex_shrink_0()
                            .text_sm()
                            .when(entry.has_children, |arrow| {
                                let path = entry.path.clone();
                                let root = entry.root.clone();
                                arrow
                                    .cursor_pointer()
                                    .child(if expanded { "▾" } else { "▸" })
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        cx.stop_propagation();
                                        let expanded = view
                                            .expanded_directories
                                            .entry(root.clone())
                                            .or_default();
                                        if !expanded.remove(&path) {
                                            expanded.insert(path.clone());
                                        }
                                        view.update_directory_tree();
                                        cx.notify();
                                    }))
                            }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("directory-label-{index}")))
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_sm()
                            .child(name)
                            .tooltip(move |window, cx| {
                                Tooltip::new(tooltip.clone()).build(window, cx)
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .ml_2()
                            .text_sm()
                            .text_color(rgb(0xa6b6c3))
                            .child(entry.track_count.to_string()),
                    )
                    .when(entry.depth == 0, |row| {
                        row.child(
                            Button::new(SharedString::from(format!("directory-remove-{index}")))
                                .icon(assets::IconName::CircleX)
                                .ghost()
                                .ml_1()
                                .mr_0()
                                .w(px(28.))
                                .h(px(28.))
                                .p_0()
                                .tooltip("Remove directory")
                                .accessibility_label("Remove directory")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    cx.stop_propagation();
                                    view.remove_directory(&root, cx);
                                })),
                        )
                    })
                    .into_any_element()
            })
            .collect()
    }

    fn library_row(&mut self, index: usize, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        match self.music_rows[index].clone() {
            MusicListRow::Album {
                directory,
                artwork_track,
                visible_track_count,
                total_track_count,
            } => self.album_row(
                index,
                directory,
                artwork_track,
                (visible_track_count, total_track_count),
                window,
                cx,
            ),
            MusicListRow::Track { filtered_index } => {
                let progress = self.album_animation.as_ref().and_then(|animation| {
                    let track = &self.tracks[self.filtered_tracks[filtered_index]];
                    (track.path.parent() == Some(animation.directory.as_path()))
                        .then(|| animation.progress(animation.started.elapsed()))
                });
                let row = self.library_track_row(filtered_index, window, cx);
                if let Some(progress) = progress {
                    div()
                        .w_full()
                        .h(px(68. * progress.max(0.04)))
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(div().h(px(68.)).flex_shrink_0().child(row))
                        .into_any_element()
                } else {
                    row
                }
            }
        }
    }

    fn album_row(
        &mut self,
        index: usize,
        directory: PathBuf,
        artwork_track: PathBuf,
        (visible_track_count, total_track_count): (usize, usize),
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let artwork_size = artwork::target_size(window.scale_factor());
        self.ensure_album_artwork(directory.clone(), artwork_track.clone(), artwork_size, cx);
        let artwork = self
            .album_artwork
            .get(&(directory.clone(), artwork_size))
            .cloned();
        let has_artwork = artwork.is_some();
        let artwork_loading = self
            .album_artwork_loading
            .contains(&(directory.clone(), artwork_size));
        let metadata = library::folder_group_metadata(
            &self.tracks,
            &directory,
            self.config.general.vgm_metadata_language,
        );
        let count = if visible_track_count == total_track_count {
            format!("{total_track_count} tracks")
        } else {
            format!("{visible_track_count} of {total_track_count} tracks")
        };
        let system_name = metadata.system_name;
        let mut details = Vec::new();
        if let Some(release_date) = metadata.release_date {
            details.push(release_date);
        }
        details.push(count);
        let details = details.join(" · ");
        let collapsed = self.collapsed_albums.contains(&directory);
        let toggle_directory = directory.clone();
        let property_directory = directory.clone();
        let has_properties = self
            .config
            .folder_properties
            .iter()
            .any(|properties| properties.path == directory);
        let row_directory = directory.clone();
        div()
            .id(SharedString::from(format!("album-row-{index}")))
            .w_full()
            .h(px(86.))
            .relative()
            .flex()
            .items_center()
            .gap_3()
            .px_2()
            .bg(rgb(0x111820))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.toggle_album_collapsed(row_directory.clone(), cx);
                cx.notify();
            }))
            .child(
                div()
                    .w(px(78.))
                    .h(px(78.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .rounded_md()
                    .bg(rgb(ARTWORK_BACKGROUND_COLOR))
                    .when_some(artwork, |cover, artwork| {
                        cover.child(
                            img(artwork)
                                .id(SharedString::from(format!("album-art-{index}")))
                                .w_full()
                                .h_full()
                                .with_fallback(|| {
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0xa6b6c3))
                                        .child("NO ART")
                                        .into_any_element()
                                }),
                        )
                    })
                    .when(!has_artwork, |cover| {
                        cover.child(
                            div()
                                .text_xs()
                                .text_color(rgb(if artwork_loading { 0xa6b6c3 } else { 0x718c9a }))
                                .child(if artwork_loading { "..." } else { "NO ART" }),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .pr(px(64.))
                    .gap_1()
                    .child(
                        div()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(19.6))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(metadata.title),
                    )
                    .child(
                        Button::new(("album-properties", index))
                            .icon(assets::IconName::Settings)
                            .ghost()
                            .small()
                            .w(px(28.))
                            .h(px(28.))
                            .p_0()
                            .absolute()
                            .right(px(40.))
                            .top(px((86. - 28.) / 2.))
                            .tooltip(if has_properties {
                                "Folder properties (configured)"
                            } else {
                                "Folder properties"
                            })
                            .accessibility_label(if has_properties {
                                "Folder properties (configured)"
                            } else {
                                "Folder properties"
                            })
                            .on_click(cx.listener(move |view, _, window, cx| {
                                cx.stop_propagation();
                                view.open_folder_properties(property_directory.clone(), window, cx);
                            })),
                    )
                    .when(has_properties, |row| {
                        row.child(
                            div()
                                .absolute()
                                .right(px(41.))
                                .top(px(29.))
                                .size(px(6.))
                                .rounded_full()
                                .bg(rgb(ACCENT_COLOR)),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .when_some(system_name, |row, system_name| {
                                row.child(system_tag(system_name))
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .text_color(rgb(0xa6b6c3))
                                    .child(details),
                            ),
                    ),
            )
            .child(
                Button::new(("album-collapse", index))
                    .icon(if collapsed {
                        assets::IconName::FolderClosed
                    } else {
                        assets::IconName::FolderOpen
                    })
                    .ghost()
                    .small()
                    .w(px(28.))
                    .h(px(28.))
                    .p_0()
                    .absolute()
                    .right(px(8.))
                    .top(px((86. - 28.) / 2.))
                    .tooltip(if collapsed {
                        "Expand album tracks"
                    } else {
                        "Collapse album tracks"
                    })
                    .accessibility_label(if collapsed {
                        "Expand album tracks"
                    } else {
                        "Collapse album tracks"
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        view.toggle_album_collapsed(toggle_directory.clone(), cx);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn library_track_row(
        &mut self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = self.track_selection_order.last().and_then(|path| {
            self.filtered_tracks
                .iter()
                .position(|&index| &self.tracks[index].path == path)
        });
        let cursor = list_cursor_index(current, self.filtered_tracks.len());
        let routing_plan = routing::RoutingPlan::new(self.routing.connections(), self.config.vgm);
        let playing_path = self
            .playing
            .and_then(|index| self.config.playlist.get(index));
        let meter_animated = !self.paused && !self.waiting_for_start;
        let track = &self.tracks[self.filtered_tracks[index]];
        let path = track.path.clone();
        let click_path = path.clone();
        let menu_path = path.clone();
        let playing = playing_path == Some(&path);
        let selected = self.selected_tracks.contains(&path);
        let focused = self.track_focus.is_focused(window) && cursor == Some(index);
        let view = cx.weak_entity();
        let metadata = track.metadata_for(self.config.general.vgm_metadata_language);
        let title = track.display_title_for(self.config.general.vgm_metadata_language);
        let artist = metadata.artist.as_deref().unwrap_or_default();
        let unsupported =
            unsupported_chips_with_plan(&track.chips, &routing_plan, &self.device_status);
        let dimmed = !unsupported.is_empty();
        let unsupported_tooltip = format!(
            "No software or routed hardware support: {}",
            unsupported.join(", ")
        );
        let title_tooltip = if dimmed {
            format!("{title}\n{unsupported_tooltip}")
        } else {
            title
        };
        let chip_list = track
            .chips
            .iter()
            .map(|chip| chip.label())
            .collect::<Vec<_>>()
            .join(", ");
        div()
            .id(SharedString::from(format!("track-row-{index}")))
            .w_full()
            .h(px(68.))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .pl_6()
            .pr_2()
            .py_2()
            .when(selected, |row| row.bg(rgb(0x304755)))
            .when(focused, |row| row.bg(rgb(0x456672)))
            .when(!focused, |row| row.hover(|style| style.bg(rgb(0x293a47))))
            .when(dimmed, |row| {
                row.tooltip(move |window, cx| {
                    Tooltip::new(unsupported_tooltip.clone()).build(window, cx)
                })
            })
            .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    view.config.playlist.push(click_path.clone());
                    view.status = "Added to playlist".into();
                    view.save();
                } else {
                    let modifiers = event.modifiers();
                    let toggle = modifiers.control || modifiers.platform;
                    let anchor = view
                        .track_anchor
                        .as_ref()
                        .filter(|_| modifiers.shift)
                        .and_then(|anchor| {
                            view.filtered_tracks
                                .iter()
                                .position(|&track| &view.tracks[track].path == anchor)
                        });
                    if let Some(anchor) = anchor {
                        select_range(
                            &mut view.selected_tracks,
                            inclusive_range(anchor, index)
                                .map(|row| view.tracks[view.filtered_tracks[row]].path.clone()),
                            toggle,
                        );
                    } else {
                        select_item(&mut view.selected_tracks, click_path.clone(), toggle);
                        view.track_anchor = Some(click_path.clone());
                    }
                    view.update_track_selection_order(Some(&click_path));
                }
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .py_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(div().flex_1().min_w_0().child(track_title(
                                SharedString::from(format!("track-title-{index}")),
                                &track.path,
                                metadata,
                                dimmed,
                                title_tooltip,
                                false,
                            )))
                            .when(playing, |row| {
                                row.child(playback_level_meter("music", index, meter_animated))
                            })
                            .when(!track.chips.is_empty(), |row| {
                                row.child(
                                    div()
                                        .id(SharedString::from(format!("chips-{index}")))
                                        .flex()
                                        .flex_shrink_0()
                                        .max_w(relative(0.35))
                                        .overflow_hidden()
                                        .items_center()
                                        .gap_1()
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(chip_list.clone()).build(window, cx)
                                        })
                                        .children(
                                            track.chips.iter().map(|chip| chip_tag(chip, dimmed)),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .w(px(48.))
                                    .flex_shrink_0()
                                    .flex()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(rgb(if dimmed { 0x303d48 } else { 0x4a606d }))
                                    .text_color(rgb(if dimmed { 0x8c9ca6 } else { 0xe7f1f3 }))
                                    .text_xs()
                                    .whitespace_nowrap()
                                    .child(music_format(&track.path)),
                            ),
                    )
                    .child(
                        div()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_sm()
                            .text_color(rgb(if dimmed { 0x778893 } else { 0xa6b6c3 }))
                            .child(artist.to_owned()),
                    ),
            )
            .context_menu(move |menu, _, cx| {
                let single = view
                    .update(cx, |view, cx| {
                        let (changed, single) =
                            select_for_context(&mut view.selected_tracks, menu_path.clone());
                        if changed {
                            view.track_anchor = Some(menu_path.clone());
                        }
                        view.update_track_selection_order(Some(&menu_path));
                        cx.notify();
                        single
                    })
                    .unwrap_or(false);
                let add_view = view.clone();
                let menu = menu.item(PopupMenuItem::new("Add selected to playlist").on_click(
                    move |_, _, cx| {
                        let _ = add_view.update(cx, |view, cx| view.add_selected_tracks(cx));
                    },
                ));
                if single {
                    let property_path = menu_path.clone();
                    let property_view = view.clone();
                    menu.item(copy_path_menu_item(menu_path.clone(), view.clone()))
                        .item(
                            PopupMenuItem::new("Properties").on_click(move |_, window, cx| {
                                let _ = property_view.update(cx, |view, cx| {
                                    view.open_properties(property_path.clone(), window, cx)
                                });
                            }),
                        )
                } else {
                    menu
                }
            })
            .into_any_element()
    }

    fn queue_rows(
        &mut self,
        range: Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let cursor = list_cursor_index(
            self.queue_selection_order.last().copied(),
            self.config.playlist.len(),
        );
        let routing_plan = routing::RoutingPlan::new(self.routing.connections(), self.config.vgm);
        range
            .map(|index| {
                let path = &self.config.playlist[index];
                let track = self
                    .track_by_path
                    .get(path)
                    .map(|&track_index| &self.tracks[track_index])
                    .or_else(|| self.playlist_tracks.get(path));
                let fallback_metadata = TrackMetadata::default();
                let metadata = track.map_or(&fallback_metadata, |track| {
                    track.metadata_for(self.config.general.vgm_metadata_language)
                });
                let system_name = track
                    .and_then(|track| {
                        track
                            .metadata_for(MetadataLanguage::English)
                            .system_name
                            .as_deref()
                    })
                    .map(str::trim)
                    .filter(|system| !system.is_empty())
                    .map(str::to_owned);
                let unsupported = track
                    .map(|track| {
                        unsupported_chips_with_plan(
                            &track.chips,
                            &routing_plan,
                            &self.device_status,
                        )
                    })
                    .unwrap_or_default();
                let unsupported_tooltip = format!(
                    "No software or routed hardware support: {}",
                    unsupported.join(", ")
                );
                let title = Track::format_display_title(path, metadata);
                let artist = metadata.artist.as_deref().unwrap_or_default().to_owned();
                let playing = self.playing == Some(index);
                let selected = self.selected_queue.contains(&index);
                let focused = self.queue_focus.is_focused(window) && cursor == Some(index);
                let view = cx.weak_entity();
                let menu_path = path.clone();
                div()
                    .id(SharedString::from(format!("queue-row-{index}")))
                    .w_full()
                    .h(px(68.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .p_2()
                    .border_l_2()
                    .border_color(rgb(if playing { ACCENT_COLOR } else { 0x17212b }))
                    .when(playing, |row| row.bg(rgb(0x223e40)))
                    .when(selected, |row| row.bg(rgb(0x304755)))
                    .when(focused, |row| row.bg(rgb(0x456672)))
                    .when(!focused, |row| row.hover(|style| style.bg(rgb(0x293a47))))
                    .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                        if event.click_count() == 2 {
                            view.play(index, cx);
                        } else {
                            let modifiers = event.modifiers();
                            let toggle = modifiers.control || modifiers.platform;
                            if modifiers.shift
                                && let Some(anchor) = view.queue_anchor
                            {
                                select_range(
                                    &mut view.selected_queue,
                                    inclusive_range(anchor, index),
                                    toggle,
                                );
                            } else {
                                select_item(&mut view.selected_queue, index, toggle);
                                view.queue_anchor = Some(index);
                            }
                            view.update_queue_selection_order(Some(index));
                            cx.notify();
                        }
                    }))
                    .child(
                        div()
                            .w(px(40.))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_sm()
                            .text_color(rgb(if playing { 0x7de0d6 } else { 0x8195a3 }))
                            .when(playing, |marker| {
                                marker.child(playback_level_meter(
                                    "playlist",
                                    index,
                                    !self.paused && !self.waiting_for_start,
                                ))
                            })
                            .when(!playing, |marker| marker.child(format!("{:02}", index + 1))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .min_w_0()
                                    .child(track_title(
                                        SharedString::from(format!("queue-title-{index}")),
                                        path,
                                        metadata,
                                        false,
                                        title,
                                        true,
                                    ))
                                    .when(!unsupported.is_empty(), |row| {
                                        row.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "queue-warning-{index}"
                                                )))
                                                .size(px(16.))
                                                .flex_shrink_0()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .rounded_full()
                                                .bg(rgb(0xc94343))
                                                .text_color(rgb(0xffffff))
                                                .text_xs()
                                                .child("!")
                                                .tooltip(move |window, cx| {
                                                    Tooltip::new(unsupported_tooltip.clone())
                                                        .build(window, cx)
                                                }),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .text_sm()
                                            .text_color(rgb(0xa6b6c3))
                                            .child(artist),
                                    )
                                    .when_some(system_name, |row, system_name| {
                                        row.child(system_tag(system_name))
                                    }),
                            ),
                    )
                    .context_menu(move |menu, _, cx| {
                        let single = view
                            .update(cx, |view, cx| {
                                let (changed, single) =
                                    select_for_context(&mut view.selected_queue, index);
                                if changed {
                                    view.queue_anchor = Some(index);
                                }
                                view.update_queue_selection_order(Some(index));
                                cx.notify();
                                single
                            })
                            .unwrap_or(false);
                        let selected_view = view.clone();
                        let all_view = view.clone();
                        let menu = menu.item(PopupMenuItem::new("Remove selected").on_click(
                            move |_, _, cx| {
                                let _ = selected_view
                                    .update(cx, |view, cx| view.remove_queue_selection(false, cx));
                            },
                        ));
                        let menu = if single {
                            menu.item(copy_path_menu_item(menu_path.clone(), view.clone()))
                        } else {
                            menu
                        };
                        menu.separator()
                            .item(
                                PopupMenuItem::new("Clear playlist").on_click(move |_, _, cx| {
                                    let _ = all_view.update(cx, |view, cx| {
                                        view.remove_queue_selection(true, cx)
                                    });
                                }),
                            )
                    })
                    .into_any_element()
            })
            .collect()
    }
    pub(super) fn library_page(
        &mut self,
        container: Div,
        window: &mut Window,
        cx: &mut Context<Self>,
        playlist_width: f32,
        keep_side_widths: bool,
    ) -> Div {
        container.child(
            h_resizable("main-panels")
                .with_state(&self.panel_state)
                .on_resize({
                    let view = cx.weak_entity();
                    move |state, _, cx| {
                        let sizes = state.read(cx).sizes();
                        if let [library, _, playlist] = sizes.as_slice() {
                            let (library, playlist) = (
                                library
                                    .as_f32()
                                    .clamp(library::MIN_PANEL_WIDTH, library::MAX_PANEL_WIDTH),
                                playlist
                                    .as_f32()
                                    .clamp(library::MIN_PANEL_WIDTH, library::MAX_PANEL_WIDTH),
                            );
                            let _ = view.update(cx, |view, cx| {
                                view.config.library_width = library;
                                view.config.playlist_width = Some(playlist);
                                view.save();
                                cx.notify();
                            });
                        }
                    }
                })
                .child(
                    resizable_panel()
                        .size(px(self.config.library_width))
                        .when(keep_side_widths, |panel| panel.fixed())
                        .size_range(px(library::MIN_PANEL_WIDTH)..px(library::MAX_PANEL_WIDTH))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .h_full()
                                .p_3()
                                .gap_2()
                                .bg(rgb(0x17212b))
                                .child(div().text_lg().child("LIBRARY"))
                                .child(
                                    div()
                                        .id("all-tracks")
                                        .px_2()
                                        .py_1()
                                        .flex()
                                        .items_center()
                                        .rounded_sm()
                                        .text_sm()
                                        .when(self.selected_directory.is_none(), |row| {
                                            row.bg(rgb(0x304755))
                                        })
                                        .hover(|style| style.bg(rgb(0x293a47)))
                                        .child(div().flex_1().min_w_0().child("All tracks"))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .ml_2()
                                                .text_color(rgb(0xa6b6c3))
                                                .child(self.tracks.len().to_string()),
                                        )
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.select_library_directory(None, cx);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_h_0()
                                        .overflow_hidden()
                                        .when(self.config.directories.is_empty(), |area| {
                                            area.justify_end().child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .items_center()
                                                    .flex_shrink_0()
                                                    .child(
                                                        Bubble::new()
                                                            .content(
                                                                BubbleContent::new()
                                                                    .bg(rgb(0x674080))
                                                                    .text_color(rgb(0xffffff)),
                                                            )
                                                            .w_full()
                                                            .max_w_full()
                                                            .child(
                                                                div()
                                                                    .flex()
                                                                    .flex_col()
                                                                    .gap_2()
                                                                    .whitespace_normal()
                                                                    .child("Add a music folder.")
                                                                    .when(
                                                                        cfg!(any(target_os = "windows", target_os = "linux")),
                                                                        |content| {
                                                                            content.child(
                                                                                div()
                                                                                    .flex()
                                                                                    .items_start()
                                                                                    .gap_1()
                                                                                    .text_xs()
                                                                                    .child(
                                                                                        div().mt(px(3.)).flex_shrink_0().child(
                                                                                            Icon::new(assets::IconName::Lightbulb).size_3(),
                                                                                        ),
                                                                                    )
                                                                                    .child(
                                                                                        div().flex_1().min_w_0().child(
                                                                                            "Windows: If the initial scan is slow, restarting NDDRV or temporarily excluding a trusted music folder from Microsoft Defender may help. Remove the exclusion afterward. NDDRV does not write to your music folder during library scanning.",
                                                                                        ),
                                                                                    ),
                                                                            )
                                                                        },
                                                                    ),
                                                            ),
                                                    )
                                                    .child(
                                                        div().text_color(rgb(0xc792ea)).child(
                                                            Icon::new(assets::IconName::ArrowDown)
                                                                .size_4(),
                                                        ),
                                                    ),
                                            )
                                        })
                                        .when(!self.config.directories.is_empty(), |area| {
                                            area.child(
                                                div()
                                                    .flex()
                                                    .flex_1()
                                                    .min_h_0()
                                                    .child(
                                                        uniform_list(
                                                            "directories",
                                                            self.visible_directories.len(),
                                                            cx.processor(|view, range, _, cx| {
                                                                view.directory_rows(range, cx)
                                                            }),
                                                        )
                                                        .flex_1()
                                                        .min_w_0()
                                                        .h_full()
                                                        .track_scroll(&self.directory_scroll),
                                                    )
                                                    .child(scrollbar(
                                                        "directory-scrollbar",
                                                        &self.directory_scroll,
                                                    )),
                                            )
                                        }),
                                )
                                .child(
                                    Button::new("add-folder")
                                        .label("+ Add directory")
                                        .disabled(self.directory_picker_open)
                                        .on_click(
                                            cx.listener(|view, _, _, cx| view.add_directory(cx)),
                                        ),
                                )
                                .child(
                                    Button::new("rescan")
                                        .label(if self.library_scan.active {
                                            "Scanning..."
                                        } else {
                                            "Rescan"
                                        })
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.scan(ScanOrigin::Rescan, cx)
                                        })),
                                ),
                        ),
                )
                .child(
                    resizable_panel().size_range(px(220.)..Pixels::MAX).child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .p_3()
                            .gap_2()
                            .child(div().text_lg().child("MUSIC"))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(self.search_input(window, cx)),
                                    )
                                    .child(
                                        Button::new("toggle-all-albums")
                                            .icon(if self.all_albums_collapsed() {
                                                assets::IconName::FolderClosed
                                            } else {
                                                assets::IconName::FolderOpen
                                            })
                                            .ghost()
                                            .small()
                                            .w(px(28.))
                                            .h(px(28.))
                                            .p_0()
                                            .disabled(
                                                !self
                                                    .tracks
                                                    .iter()
                                                    .any(|track| track.path.parent().is_some()),
                                            )
                                            .tooltip(if self.all_albums_collapsed() {
                                                "Expand all albums"
                                            } else {
                                                "Collapse all albums"
                                            })
                                            .accessibility_label(if self.all_albums_collapsed() {
                                                "Expand all albums"
                                            } else {
                                                "Collapse all albums"
                                            })
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                let collapse = !view.all_albums_collapsed();
                                                view.set_all_albums_collapsed(collapse);
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .id("music-list-container")
                                    .track_focus(&self.track_focus)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|view, _, window, cx| {
                                            view.track_focus.focus(window, cx);
                                        }),
                                    )
                                    .on_key_down(cx.listener(
                                        |view, event: &KeyDownEvent, window, cx| {
                                            if !view.track_focus.is_focused(window) {
                                                return;
                                            }
                                            match list_key(
                                                &event.keystroke,
                                                DetailsSelection::Music,
                                            ) {
                                                Some(ListKey::SelectAll) => {
                                                    view.select_all_tracks()
                                                }
                                                Some(ListKey::Up) => {
                                                    view.move_track_selection(false, false)
                                                }
                                                Some(ListKey::Down) => {
                                                    view.move_track_selection(true, false)
                                                }
                                                Some(ListKey::ExtendUp) => {
                                                    view.move_track_selection(false, true)
                                                }
                                                Some(ListKey::ExtendDown) => {
                                                    view.move_track_selection(true, true)
                                                }
                                                Some(ListKey::Add)
                                                    if !view.selected_tracks.is_empty() =>
                                                {
                                                    view.add_selected_tracks(cx)
                                                }
                                                _ => return,
                                            }
                                            cx.stop_propagation();
                                            cx.notify();
                                        },
                                    ))
                                    .flex()
                                    .flex_1()
                                    .min_h_0()
                                    .child(
                                        list(
                                            self.library_scroll.clone(),
                                            cx.processor(|view, index, window, cx| {
                                                view.library_row(index, window, cx)
                                            }),
                                        )
                                        .flex_1()
                                        .min_w_0()
                                        .h_full(),
                                    )
                                    .child(scrollbar("library-scrollbar", &self.library_scroll)),
                            ),
                    ),
                )
                .child(
                    resizable_panel()
                        .size(px(playlist_width))
                        .when(keep_side_widths, |panel| panel.fixed())
                        .size_range(px(library::MIN_PANEL_WIDTH)..px(library::MAX_PANEL_WIDTH))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .h_full()
                                .p_3()
                                .gap_2()
                                .bg(rgb(0x17212b))
                                .child(div().text_lg().child("PLAYLIST"))
                                .child(self.transport(cx))
                                .child(
                                    div()
                                        .id("playlist-list-container")
                                        .track_focus(&self.queue_focus)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|view, _, window, cx| {
                                                view.queue_focus.focus(window, cx);
                                            }),
                                        )
                                        .on_key_down(cx.listener(
                                            |view, event: &KeyDownEvent, window, cx| {
                                                if !view.queue_focus.is_focused(window) {
                                                    return;
                                                }
                                                match list_key(
                                                    &event.keystroke,
                                                    DetailsSelection::Playlist,
                                                ) {
                                                    Some(ListKey::SelectAll) => {
                                                        view.select_all_queue()
                                                    }
                                                    Some(ListKey::Up) => {
                                                        view.move_queue_selection(false, false)
                                                    }
                                                    Some(ListKey::Down) => {
                                                        view.move_queue_selection(true, false)
                                                    }
                                                    Some(ListKey::ExtendUp) => {
                                                        view.move_queue_selection(false, true)
                                                    }
                                                    Some(ListKey::ExtendDown) => {
                                                        view.move_queue_selection(true, true)
                                                    }
                                                    Some(ListKey::Play) => {
                                                        let Some(index) = single_queue_selection(
                                                            &view.selected_queue,
                                                            view.config.playlist.len(),
                                                        ) else {
                                                            return;
                                                        };
                                                        view.play(index, cx);
                                                    }
                                                    Some(ListKey::Delete) => {
                                                        view.delete_queue_selection(cx)
                                                    }
                                                    _ => return,
                                                }
                                                cx.stop_propagation();
                                                cx.notify();
                                            },
                                        ))
                                        .flex()
                                        .flex_1()
                                        .min_h_0()
                                        .child(
                                            uniform_list(
                                                "queue-list",
                                                self.config.playlist.len(),
                                                cx.processor(|view, range, window, cx| {
                                                    view.queue_rows(range, window, cx)
                                                }),
                                            )
                                            .track_scroll(&self.queue_scroll)
                                            .flex_1()
                                            .min_w_0()
                                            .h_full(),
                                        )
                                        .child(scrollbar("queue-scrollbar", &self.queue_scroll)),
                                )
                                .child(self.track_details()),
                        ),
                ),
        )
    }
}
