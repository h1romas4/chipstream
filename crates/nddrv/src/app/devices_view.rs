use gpui_kit::*;

use super::{
    ACCENT_COLOR, AppView, Button, ButtonVariants, DeviceStatus, Disableable, FluentBuilder, Input,
    Notification, ScrollableElement, Select, Sizable, Tooltip, WindowExt, can_remove_device,
    connection_action, error_notification, mame, mame_system_row, patchbay, routing,
    setting_path_display,
};

impl AppView {
    fn routing_view(&self, cx: &mut Context<Self>) -> Div {
        let editable = self.playing.is_none()
            && self.mame_server.is_none()
            && !self.device_status.values().any(|status| {
                matches!(
                    status,
                    DeviceStatus::Connecting | DeviceStatus::Disconnecting
                )
            });
        let vgm_settings = if self.playing.is_some() {
            self.player.active_vgm_settings()
        } else {
            self.config.vgm
        };
        let routing_plan = routing::RoutingPlan::new(self.routing.connections(), vgm_settings);
        let graph = patchbay::build(
            &self.config.routing.devices,
            &self.device_status,
            &routing_plan,
        );
        let mame_route = self.mame_route();
        let mame_plugin = mame_route
            .as_ref()
            .and_then(|route| route.as_ref().ok())
            .copied();
        let mame_systems = mame::Plugin::all_systems();
        let connected_systems = mame_systems
            .iter()
            .map(|system| {
                mame_plugin.is_some_and(|plugin| plugin.supported_systems().contains(system))
            })
            .collect::<Vec<_>>();
        let connected_device_count = graph
            .devices
            .iter()
            .filter(|device| device.connected)
            .count();
        let mame_connector_y = patchbay::mame_server_connector_y(connected_device_count);
        let target_height = if self.mame_mode {
            patchbay::HEADER
                + patchbay::ROW * mame_systems.len().max(1) as f32
                + patchbay::MAME_SYSTEM_GAP * mame_systems.len().saturating_sub(1) as f32
                + 16.
        } else {
            graph.emulator_height
        };
        let graph_height = graph.height.max(target_height);
        let mut panels = vec![
            div()
                .absolute()
                .left(px(patchbay::SOURCE_X))
                .top(px(0.))
                .w(px(patchbay::SOURCE_WIDTH))
                .when(!self.mame_mode, |panel| panel.h(px(graph.emulator_height)))
                .rounded_md()
                .border_1()
                .border_color(rgb(0x30414d))
                .bg(rgb(0x1b2933))
                .child(
                    div()
                        .px_2()
                        .h(px(patchbay::HEADER))
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap_1()
                        .child(
                            Button::new("routing-input-sequencer")
                                .label("Sequencer")
                                .small()
                                .toggled(!self.mame_mode)
                                .when(!self.mame_mode, |button| button.primary())
                                .when(self.mame_mode, |button| button.ghost())
                                .disabled(self.mame_server.is_some())
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if view.mame_server.is_none() {
                                        view.mame_mode = false;
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            Button::new("routing-input-mame")
                                .label("MAME Bridge")
                                .small()
                                .toggled(self.mame_mode)
                                .when(self.mame_mode, |button| button.primary())
                                .when(!self.mame_mode, |button| button.ghost())
                                .disabled(self.mame_server.is_some())
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if view.mame_server.is_none() {
                                        view.mame_mode = true;
                                        cx.notify();
                                    }
                                })),
                        ),
                )
                .when(self.mame_mode, |panel| panel.child(self.mame_view(cx)))
                .into_any_element(),
            div()
                .absolute()
                .left(px(patchbay::TARGET_X))
                .top(px(0.))
                .w(px(patchbay::TARGET_WIDTH))
                .h(px(target_height))
                .rounded_md()
                .border_1()
                .border_color(rgb(0x30414d))
                .bg(rgb(0x1b2933))
                .child(
                    div()
                        .px_3()
                        .h(px(patchbay::HEADER))
                        .flex()
                        .items_center()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if self.mame_mode { "MAME" } else { "Emulation" }),
                )
                .when(self.mame_mode, |panel| {
                    panel.child(
                        div()
                            .px_2()
                            .pb_2()
                            .flex()
                            .flex_col()
                            .gap(px(patchbay::MAME_SYSTEM_GAP))
                            .children(mame_systems.iter().map(|system| mame_system_row(system))),
                    )
                })
                .into_any_element(),
        ];
        let mut nodes = Vec::new();
        if self.mame_mode {
            let mame_connected = self.mame_server.is_some() && self.mame_status == "Connected";
            for x in [
                patchbay::MAME_LEFT_CONNECTOR_X,
                patchbay::MAME_RIGHT_CONNECTOR_X,
            ] {
                nodes.push(
                    div()
                        .absolute()
                        .left(px(x - 4.))
                        .top(px(mame_connector_y - 4.))
                        .size(px(8.))
                        .rounded_full()
                        .bg(rgb(if mame_connected {
                            ACCENT_COLOR
                        } else {
                            0x6a8e9c
                        }))
                        .into_any_element(),
                );
            }
            for index in 0..mame_systems.len() {
                nodes.push(
                    div()
                        .absolute()
                        .left(px(patchbay::TARGET_X + patchbay::TARGET_WIDTH - 4.))
                        .top(px(
                            patchbay::mame_system_row_y(index) + (patchbay::ROW - 8.) / 2.
                        ))
                        .size(px(8.))
                        .rounded_full()
                        .bg(rgb(ACCENT_COLOR))
                        .into_any_element(),
                );
            }
        }
        for (index, source) in graph
            .sources
            .iter()
            .copied()
            .enumerate()
            .filter(|_| !self.mame_mode)
        {
            let y = patchbay::row_y(index);
            let hardware = match source {
                patchbay::Source::Hardware(chip, instance) => Some((chip, instance)),
                patchbay::Source::Software(_, _) => None,
            };
            let selected = hardware.is_some() && hardware == self.selected_source;
            let mut source_node = div()
                .id(SharedString::from(format!("source-{index}")))
                .absolute()
                .left(px(patchbay::SOURCE_X - 4.))
                .top(px(y))
                .w(px(patchbay::SOURCE_WIDTH + 8.))
                .h(px(patchbay::ROW))
                .flex()
                .items_center()
                .justify_between()
                .rounded_sm()
                .when(selected, |row| row.bg(rgb(0x304755)))
                .child(div().size(px(8.)).rounded_full().bg(rgb(if selected {
                    0x7de0d6
                } else {
                    0x6a8e9c
                })))
                .child(div().text_sm().child(source.label()))
                .child(div().size(px(8.)).rounded_full().bg(rgb(if selected {
                    0x7de0d6
                } else {
                    0x6a8e9c
                })));
            if editable && let Some((chip, instance)) = hardware {
                source_node = source_node
                    .cursor_pointer()
                    .hover(|row| row.bg(rgb(0x293a47)))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.selected_source = Some((chip, instance));
                        cx.notify();
                    }));
            }
            nodes.push(source_node.into_any_element());
            let silent = source.is_silent(&routing_plan);
            let target_label = source.emulator_label(&routing_plan);
            let mut target_node = div()
                .id(SharedString::from(format!("emulator-{index}")))
                .absolute()
                .left(px(patchbay::TARGET_X + 8.))
                .top(px(y))
                .w(px(patchbay::TARGET_WIDTH - 4.))
                .h(px(patchbay::ROW))
                .flex()
                .items_center()
                .justify_between()
                .rounded_sm()
                .child(
                    div()
                        .ml_4()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .when(silent, |label| label.text_color(rgb(0x9aabb5)))
                        .child(target_label),
                )
                .child(
                    div()
                        .size(px(8.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(rgb(0x6a8e9c)),
                )
                .when(silent, |node| {
                    node.tooltip(|window, cx| {
                        Tooltip::new("No software route is available").build(window, cx)
                    })
                });
            if editable && selected {
                target_node = target_node
                    .bg(rgb(0x244047))
                    .cursor_pointer()
                    .hover(|row| row.bg(rgb(0x293a47)))
                    .on_click(cx.listener(|view, _, _, cx| view.assign_source(None, cx)));
            }
            nodes.push(target_node.into_any_element());
        }
        for device in &graph.devices {
            let id = device.id;
            let status = self.device_status.get(&id);
            let busy = matches!(
                status,
                Some(DeviceStatus::Connecting | DeviceStatus::Disconnecting)
            );
            let can_remove =
                can_remove_device(id, &self.config.routing.devices, &self.device_status);
            let port = &self
                .device_ports
                .get(&id)
                .expect("each device has a port selector")
                .select;
            let selected_port = port.read(cx).selected_value().is_some();
            let (connection_icon, connection_label) = connection_action(status);
            let status_label = match status {
                Some(DeviceStatus::Connecting) => "Connecting...",
                Some(DeviceStatus::Connected(_)) => "Connected",
                Some(DeviceStatus::Disconnecting) => "Disconnecting...",
                None => "Disconnected",
            };
            panels.push(
                div()
                    .absolute()
                    .left(px(patchbay::DEVICE_X))
                    .top(px(device.top))
                    .w(px(patchbay::DEVICE_WIDTH))
                    .h(px(device.height))
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(0x30414d))
                    .bg(rgb(0x1b2933))
                    .child(
                        div()
                            .p_2()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_ellipsis()
                                            .child(device.name.clone()),
                                    )
                                    .when(can_remove, |row| {
                                        row.child(
                                            Button::new(("remove-device", id as usize))
                                                .label("×")
                                                .disabled(status.is_some() || !editable)
                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                    view.remove_device(id, cx)
                                                })),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .mt_1()
                                    .gap_1()
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Select::new(port)
                                                .placeholder("Select serial port")
                                                .w_full()
                                                .disabled(device.connected || busy || !editable),
                                        ),
                                    )
                                    .child(
                                        Button::new(("scan-ports", id as usize))
                                            .icon(assets::IconName::RefreshCw)
                                            .w(px(28.))
                                            .h(px(28.))
                                            .p_0()
                                            .tooltip(if self.scanning_ports {
                                                "Searching ports..."
                                            } else {
                                                "Search ports"
                                            })
                                            .accessibility_label("Search ports")
                                            .disabled(self.scanning_ports)
                                            .on_click(
                                                cx.listener(|view, _, _, cx| {
                                                    view.refresh_ports(cx)
                                                }),
                                            ),
                                    )
                                    .child(
                                        Button::new(("connect-device", id as usize))
                                            .icon(connection_icon)
                                            .w(px(28.))
                                            .h(px(28.))
                                            .p_0()
                                            .tooltip(connection_label)
                                            .accessibility_label(connection_label)
                                            .disabled(
                                                busy || !editable
                                                    || (!device.connected && !selected_port),
                                            )
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.connect_device(id, cx)
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(if device.connected {
                                        0x81d88a
                                    } else {
                                        0xa6b6c3
                                    }))
                                    .child(status_label),
                            ),
                    )
                    .into_any_element(),
            );
            for (index, label) in device.extra_labels.iter().enumerate() {
                nodes.push(
                    div()
                        .absolute()
                        .left(px(patchbay::DEVICE_X + 8.))
                        .top(px(device.top
                            + patchbay::DEVICE_HEADER
                            + patchbay::ROW * (device.endpoints.len() + index) as f32))
                        .w(px(patchbay::DEVICE_WIDTH - 16.))
                        .h(px(patchbay::ROW))
                        .text_sm()
                        .text_color(rgb(0xf2a968))
                        .child(label.clone())
                        .into_any_element(),
                );
            }
            for endpoint in &device.endpoints {
                let id = device.id;
                let chip = endpoint.chip;
                let instance = endpoint.instance;
                let compatible = editable
                    && !self.mame_mode
                    && endpoint.available
                    && self
                        .selected_source
                        .is_some_and(|(source, _)| source == chip);
                let label = format!(
                    "{} #{}{}",
                    chip.name(),
                    instance.number() + 1,
                    if endpoint.available {
                        ""
                    } else {
                        " (unavailable)"
                    }
                );
                let mut node = div()
                    .id(SharedString::from(format!(
                        "target-{id}-{}-{}",
                        chip.name(),
                        instance.number()
                    )))
                    .absolute()
                    .left(px(patchbay::DEVICE_X - 4.))
                    .top(px(endpoint.y))
                    .w(px(patchbay::DEVICE_WIDTH))
                    .h(px(patchbay::ROW))
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded_sm()
                    .child(
                        div()
                            .size(px(8.))
                            .rounded_full()
                            .bg(rgb(if endpoint.available {
                                0x6a8e9c
                            } else {
                                0xf2a968
                            })),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(if endpoint.available {
                                0xe4edf2
                            } else {
                                0xf2a968
                            }))
                            .child(label),
                    );
                if compatible {
                    node = node
                        .bg(rgb(0x244047))
                        .cursor_pointer()
                        .hover(|row| row.bg(rgb(0x293a47)))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.assign_source(Some((id, instance)), cx)
                        }));
                }
                nodes.push(node.into_any_element());
            }
        }
        let cables = if self.mame_mode {
            let selected_device = mame_plugin.and(self.mame_device);
            let mut cables = graph.mame_device_cables(
                selected_device,
                mame_plugin.map_or(&[], mame::Plugin::output_chips),
            );
            let mame_connected = self.mame_server.is_some() && self.mame_status == "Connected";
            cables.extend(graph.mame_system_cables(
                selected_device,
                &connected_systems,
                mame_connected,
            ));
            cables
        } else {
            graph.cables
        };
        div().flex().flex_col().gap_3()
            .child(div().flex().items_center().gap_2()
                .child(div().flex_shrink_0().text_lg().whitespace_nowrap().child("ROUTING CONNECTIONS"))
                .when(self.playing.is_some() || self.mame_server.is_some(), |row| {
                    let message = if self.mame_server.is_some() {
                        "Stop the MAME server to edit devices."
                    } else {
                        "Stop playback to edit connections."
                    };
                    row.child(div().id("routing-edit-warning").ml_4().min_w_0().text_sm()
                        .text_color(rgb(0xf2a968)).overflow_hidden().text_ellipsis().whitespace_nowrap()
                        .tooltip(move |window, cx| Tooltip::new(message).build(window, cx))
                        .child(message))
                })
                .when(self.config.routing.devices.last().is_some_and(|device| matches!(self.device_status.get(&device.id), Some(DeviceStatus::Connected(_)))), |row| {
                    row.child(div().flex_shrink_0().child(Button::new("add-device-box").label("Add NanoDrive")
                        .disabled(!editable)
                        .on_click(cx.listener(|view, _, window, cx| view.add_empty_device(window, cx)))))
                }))
            .child(div().mb_1().text_sm().text_color(rgb(0xa6b6c3)).child(if self.mame_mode {
                "A connected NanoDrive is routed automatically. Start the server before MAME."
            } else {
                "Connected devices are routed automatically. Select a sequencer source, then a matching target to change it. Hardware timing is best-effort."
            }))
            .child(div().id("patchbay-scroll").w_full().h(px(graph_height)).overflow_x_scrollbar()
                .child(div().relative().w(px(patchbay::WIDTH)).h(px(graph_height))
                    .child(canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            for cable in &cables {
                                let start = point(bounds.origin.x + px(cable.source_x),
                                    bounds.origin.y + px(cable.source_y));
                                let end = point(bounds.origin.x + px(cable.target_x),
                                    bounds.origin.y + px(cable.target_y));
                                let mut path = PathBuilder::stroke(px(if cable.hardware { 2.5 } else { 1.5 }));
                                if !cable.available { path = path.dash_array(&[px(6.), px(4.)]); }
                                path.move_to(start);
                                let control_offset = (end.x - start.x) * 0.45;
                                path.cubic_bezier_to(end, point(start.x + control_offset, start.y),
                                    point(end.x - control_offset, end.y));
                                if let Ok(path) = path.build() {
                                    let color = if !cable.available {
                                        0xf2a968
                                    } else if cable.highlighted {
                                        ACCENT_COLOR
                                    } else {
                                        0x466370
                                    };
                                    window.paint_path(path, rgb(color));
                                }
                            }
                        }
                    ).absolute().top_0().left_0().w(px(patchbay::WIDTH)).h(px(graph_height)))
                    .children(panels)
                    .children(nodes)))
    }

    pub(super) fn devices_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("device-list")
            .size_full()
            .overflow_y_scrollbar()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .p_4()
                    .gap_3()
                    .child(self.routing_view(cx)),
            )
    }

    fn mame_home_controls(&self, cx: &mut Context<Self>) -> Div {
        let busy = self.mame_server.is_some();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .mt_2()
                    .mb_1()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("MAME HOME directory"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(setting_path_display(
                        "mame-home-path",
                        self.config.general.mame_home.as_deref(),
                        "Not set",
                        "Select the directory containing the MAME executable",
                        cx,
                    ))
                    .child(
                        Button::new("mame-home-choose")
                            .icon(assets::IconName::FolderOpen)
                            .ghost()
                            .small()
                            .tooltip("Choose MAME directory")
                            .accessibility_label("Choose MAME directory")
                            .disabled(busy || self.mame_home_picker_open)
                            .on_click(cx.listener(|view, _, _, cx| view.choose_mame_home(cx))),
                    )
                    .child(
                        Button::new("mame-home-clear")
                            .icon(assets::IconName::CircleX)
                            .ghost()
                            .small()
                            .tooltip("Clear MAME directory")
                            .accessibility_label("Clear MAME directory")
                            .disabled(busy || self.config.general.mame_home.is_none())
                            .on_click(cx.listener(|view, _, _, cx| {
                                if view.mame_server.is_none() {
                                    view.config.general.mame_home = None;
                                    view.save();
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .child(
                Button::new("mame-install-plugins")
                    .label("Install MAME plugins")
                    .small()
                    .disabled(busy || self.config.general.mame_home.is_none())
                    .tooltip("Install bundled plugins, replacing existing plugin files")
                    .on_click(cx.listener(|view, _, window, cx| {
                        if view.mame_server.is_some() {
                            return;
                        }
                        let Some(home) = view.config.general.mame_home.as_deref() else {
                            return;
                        };
                        match mame::install_plugins(home) {
                            Ok(()) => window.push_notification(
                                Notification::success(format!(
                                    "Installed NanoDrive plugins in {}",
                                    home.join("plugins").display()
                                ))
                                .title("MAME plugins installed"),
                                cx,
                            ),
                            Err(error) => window.push_notification(
                                error_notification(
                                    "MAME plugin installation failed",
                                    format!("{error:#}"),
                                ),
                                cx,
                            ),
                        }
                    })),
            )
    }

    fn mame_view(&self, cx: &mut Context<Self>) -> Div {
        let busy = self.mame_server.is_some();
        let route = self.mame_route();
        let nodes = self
            .config
            .routing
            .devices
            .iter()
            .filter(|device| {
                matches!(
                    self.device_status.get(&device.id),
                    Some(DeviceStatus::Connected(_))
                )
            })
            .map(|device| {
                let id = device.id;
                let name = if device.name.is_empty() {
                    device.port.clone()
                } else {
                    device.name.clone()
                };
                Button::new(("mame-device", id as usize))
                    .label(name)
                    .small()
                    .w_full()
                    .h(px(patchbay::MAME_DEVICE_BUTTON_HEIGHT))
                    .toggled(self.mame_device == Some(id))
                    .when(self.mame_device == Some(id), |button| button.primary())
                    .disabled(busy)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.mame_device = Some(id);
                        cx.notify();
                    }))
            })
            .collect::<Vec<_>>();
        let has_devices = !nodes.is_empty();
        div()
            .px_2()
            .pb_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .h(px(patchbay::MAME_OUTPUT_HEADER_HEIGHT))
                    .flex()
                    .items_center()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Output NanoDrive"),
            )
            .child(
                div()
                    .h(px(patchbay::mame_output_devices_height(nodes.len())))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(patchbay::MAME_DEVICE_BUTTON_GAP))
                    .children(nodes)
                    .when(!has_devices, |row| {
                        row.child(
                            div()
                                .text_xs()
                                .text_color(rgb(0xf2a968))
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child("Connect a NanoDrive using the controls on the right."),
                        )
                    }),
            )
            .child(
                div()
                    .h(px(patchbay::MAME_DIVIDER_HEIGHT))
                    .w_full()
                    .bg(rgb(0x30414d)),
            )
            .child(
                div()
                    .h(px(patchbay::MAME_SERVER_HEADER_HEIGHT))
                    .flex()
                    .items_center()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("MAME bridge server"),
            )
            .child(
                div()
                    .h(px(patchbay::MAME_SERVER_ROW_HEIGHT))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.mame_address)
                                .readonly(true)
                                .small()
                                .w_full(),
                        ),
                    )
                    .child(
                        Button::new("mame-server-toggle")
                            .icon(if busy {
                                assets::IconName::Square
                            } else {
                                assets::IconName::Play
                            })
                            .small()
                            .tooltip(if busy {
                                "Stop MAME server"
                            } else {
                                "Start MAME server"
                            })
                            .accessibility_label(if busy {
                                "Stop MAME server"
                            } else {
                                "Start MAME server"
                            })
                            .disabled(if busy {
                                self.mame_status == "Stopping..."
                            } else {
                                !matches!(route, Some(Ok(_))) || self.playing.is_some()
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                if let Some(server) = &view.mame_server {
                                    server.stop();
                                    view.mame_status = "Stopping...";
                                    cx.notify();
                                    return;
                                }
                                if let Some(id) = view.mame_device {
                                    if view.playing.is_some() || view.mame_server.is_some() {
                                        return;
                                    }
                                    let Some(Ok(plugin)) = view.mame_route() else {
                                        return;
                                    };
                                    if matches!(
                                        plugin,
                                        mame::Plugin::NanoDrive7 | mame::Plugin::NanoDrive8
                                    ) && view.config.general.mame_home.is_none()
                                    {
                                        view.pending_errors.push(error_notification(
                                            "MAME HOME not set",
                                            "Select the MAME directory in Routing > MAME.",
                                        ));
                                        cx.notify();
                                        return;
                                    }
                                    view.mame_status = "Starting...";
                                    view.mame_server = Some(mame::Server::start(
                                        view.device_service.playback_handle(),
                                        id,
                                        plugin,
                                        view.config.general.mame_home.clone(),
                                    ));
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0xa6b6c3))
                    .child(self.mame_status),
            )
            .when_some(route.and_then(Result::err), |panel, message| {
                panel.child(div().text_sm().text_color(rgb(0xf2a968)).child(message))
            })
            .child(div().w_full().h(px(1.)).bg(rgb(0x30414d)))
            .child(self.mame_home_controls(cx))
            .child(div().w_full().h(px(1.)).bg(rgb(0x30414d)))
            .child(
                div()
                    .mt_2()
                    .mb_1()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("MAME launch command"),
            )
            .when_some(route.and_then(Result::ok), |panel, plugin| {
                let command = match plugin {
                    mame::Plugin::NanoDrive6 => &self.mame_nd6_command,
                    mame::Plugin::NanoDrive7 => &self.mame_nd7_command,
                    mame::Plugin::NanoDrive8 => &self.mame_nd8_command,
                };
                panel.child(Input::new(command).readonly(true).small().w_full())
            })
            .when(!matches!(route, Some(Ok(_))), |panel| {
                panel
                    .child(
                        Input::new(&self.mame_nd6_command)
                            .readonly(true)
                            .small()
                            .w_full(),
                    )
                    .child(
                        Input::new(&self.mame_nd7_command)
                            .readonly(true)
                            .small()
                            .w_full(),
                    )
                    .child(
                        Input::new(&self.mame_nd8_command)
                            .readonly(true)
                            .small()
                            .w_full(),
                    )
            })
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0xa6b6c3))
                    .child("MAME audio remains enabled."),
            )
    }
}
