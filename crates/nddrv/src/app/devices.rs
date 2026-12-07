use std::collections::{HashMap, HashSet};

use gpui_kit::component::IndexPath;
use gpui_kit::component::select::{SearchableVec, SelectEvent, SelectState};
use gpui_kit::*;

use super::{AppView, DevicePort, DeviceStatus, device, error_notification, mame, routing};

impl AppView {
    // Devices and routing.
    pub(super) fn choose_mame_home(&mut self, cx: &mut Context<Self>) {
        if self.mame_home_picker_open {
            return;
        }
        self.mame_home_picker_open = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let selection = cx
                .background_spawn(async { rfd::FileDialog::new().pick_folder() })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.mame_home_picker_open = false;
                cx.notify();
                if let Some(path) = selection {
                    match path.canonicalize() {
                        Ok(path) => {
                            if view.mame_server.is_some() {
                                view.pending_errors.push(error_notification(
                                    "Cannot change MAME HOME",
                                    "Stop the MAME server before changing MAME HOME.",
                                ));
                                cx.notify();
                                return;
                            }
                            view.config.general.mame_home = Some(path);
                            view.save();
                            cx.notify();
                        }
                        Err(error) => {
                            view.pending_errors.push(error_notification(
                                "Cannot open MAME HOME",
                                format!("{}: {error}", path.display()),
                            ));
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn refresh_ports(&mut self, cx: &mut Context<Self>) {
        if self.scanning_ports {
            return;
        }
        match self.device_service.scan_ports() {
            Ok(()) => self.scanning_ports = true,
            Err(error) => self.pending_errors.push(error_notification(
                "Serial port scan error",
                format!("{error:#}"),
            )),
        }
        cx.notify();
    }

    fn available_devices(&self) -> HashMap<u64, Vec<ndsif::CapabilityEntry>> {
        self.device_status
            .iter()
            .filter_map(|(&id, status)| match status {
                DeviceStatus::Connected(entries) => Some((id, entries.clone())),
                _ => None,
            })
            .collect()
    }

    fn refresh_routing(&mut self, reset: bool) {
        let available = self.available_devices();
        if reset {
            self.routing.reset(&self.config.routing.devices, &available);
        } else {
            self.routing
                .refresh(&self.config.routing.devices, &available);
        }
        self.selected_source = None;
    }

    pub(super) fn add_empty_device(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self
            .config
            .routing
            .devices
            .iter()
            .map(|device| device.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
        else {
            self.pending_errors.push(error_notification(
                "Could not add NanoDrive",
                "No more device IDs are available",
            ));
            return;
        };
        self.config.routing.devices.push(routing::Device {
            id,
            name: String::new(),
            port: String::new(),
            baud_rate: device::BAUD_RATE,
        });
        self.device_ports
            .insert(id, device_port(id, "", &self.available_ports, window, cx));
        self.save();
    }

    pub(super) fn connect_device(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.playing.is_some() || self.mame_server.is_some() {
            self.pending_errors.push(error_notification(
                "NanoDrive error",
                "Stop playback or the MAME server before changing devices.",
            ));
            cx.notify();
            return;
        }
        let Some(device) = self
            .config
            .routing
            .devices
            .iter()
            .find(|device| device.id == id)
            .cloned()
        else {
            self.pending_errors.push(error_notification(
                "NanoDrive error",
                "Device no longer exists",
            ));
            cx.notify();
            return;
        };
        let result = if matches!(
            self.device_status.get(&id),
            Some(DeviceStatus::Connected(_))
        ) {
            self.device_service
                .disconnect(id)
                .map(|_| DeviceStatus::Disconnecting)
        } else {
            let Some(port) = self
                .device_ports
                .get(&id)
                .and_then(|state| state.select.read(cx).selected_value().cloned())
            else {
                self.pending_errors.push(error_notification(
                    "NanoDrive connection error",
                    "Select a serial port.",
                ));
                cx.notify();
                return;
            };
            if self
                .config
                .routing
                .devices
                .iter()
                .any(|other| other.id != id && other.port == port)
            {
                self.pending_errors.push(error_notification(
                    "NanoDrive connection error",
                    "That serial port is already assigned to another box.",
                ));
                cx.notify();
                return;
            }
            let mut device = device;
            device.port = port;
            if let Some(saved) = self
                .config
                .routing
                .devices
                .iter_mut()
                .find(|saved| saved.id == id)
            {
                *saved = device.clone();
            }
            self.save();
            self.device_service
                .connect(device)
                .map(|_| DeviceStatus::Connecting)
        };
        match result {
            Ok(status) => {
                self.device_status.insert(id, status);
                self.suggestion_index = 0;
                self.update_filter(cx);
            }
            Err(error) => self.pending_errors.push(error_notification(
                "NanoDrive connection error",
                format!("{error:#}"),
            )),
        }
        cx.notify();
    }

    pub(super) fn remove_device(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.device_status.contains_key(&id) {
            self.pending_errors.push(error_notification(
                "Cannot remove NanoDrive",
                "Disconnect the device first.",
            ));
        } else if !can_remove_device(id, &self.config.routing.devices, &self.device_status) {
            self.pending_errors.push(error_notification(
                "Cannot remove NanoDrive",
                "The last NanoDrive box must be kept for new connections.",
            ));
        } else {
            self.config.routing.devices.retain(|device| device.id != id);
            self.device_ports.remove(&id);
            self.save();
        }
        cx.notify();
    }

    pub(super) fn assign_source(
        &mut self,
        target: Option<(u64, routing::ChipInstance)>,
        cx: &mut Context<Self>,
    ) {
        let Some((chip, source)) = self.selected_source else {
            self.pending_errors.push(error_notification(
                "Routing error",
                "Select a source first.",
            ));
            cx.notify();
            return;
        };
        if let Some((id, instance)) = target {
            let supported = matches!(self.device_status.get(&id),
                Some(DeviceStatus::Connected(entries)) if chip.advertised(instance, entries));
            if !supported {
                self.pending_errors.push(error_notification(
                    "Routing error",
                    "The device is disconnected or does not advertise this chip instance.",
                ));
                cx.notify();
                return;
            }
        }
        let available = self.available_devices();
        match self.routing.set_route(
            chip,
            source,
            target,
            &self.config.routing.devices,
            &available,
        ) {
            Ok(()) => self.selected_source = None,
            Err(error) => self
                .pending_errors
                .push(error_notification("Routing error", format!("{error:#}"))),
        }
        cx.notify();
    }

    fn select_preferred_mame_device(&mut self) {
        if self.mame_server.is_none() {
            self.mame_device = preferred_mame_device(
                &self.config.routing.devices,
                &self.device_status,
                &self.device_models,
            );
        }
    }

    pub(super) fn mame_route(&self) -> Option<Result<mame::Plugin, &'static str>> {
        let id = self.mame_device?;
        if !self
            .config
            .routing
            .devices
            .iter()
            .any(|device| device.id == id)
        {
            return None;
        }
        let Some(DeviceStatus::Connected(capabilities)) = self.device_status.get(&id) else {
            return None;
        };
        Some(match self.device_models.get(&id) {
            Some(model) => mame::Plugin::for_device(model, capabilities),
            None => Err("NanoDrive model information is unavailable."),
        })
    }

    pub(super) fn poll_mame(&mut self, cx: &mut Context<Self>) {
        let mut mame_events = Vec::new();
        if let Some(server) = self.mame_server.as_ref() {
            loop {
                match server.events.try_recv() {
                    Ok(event @ mame::ServerEvent::Finished(_)) => {
                        mame_events.push(event);
                        break;
                    }
                    Ok(event) => mame_events.push(event),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        mame_events.push(mame::ServerEvent::Finished(Err(
                            "MAME server worker stopped unexpectedly".into(),
                        )));
                        break;
                    }
                }
            }
        }
        for event in mame_events {
            match event {
                mame::ServerEvent::Waiting if self.mame_status != "Stopping..." => {
                    self.mame_status = "Waiting for MAME"
                }
                mame::ServerEvent::Connected if self.mame_status != "Stopping..." => {
                    self.mame_status = "Connected"
                }
                mame::ServerEvent::Warning(message) => self
                    .pending_errors
                    .push(error_notification("MAME bridge", message)),
                mame::ServerEvent::Finished(result) => {
                    self.mame_server = None;
                    self.mame_status = "Stopped";
                    if self.mame_route().is_none() {
                        self.select_preferred_mame_device();
                    }
                    if let Err(message) = result {
                        self.pending_errors
                            .push(error_notification("MAME server error", message));
                    }
                }
                _ => {}
            }
            cx.notify();
        }
    }

    pub(super) fn poll_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while let Ok(event) = self.device_service.events.try_recv() {
            match event {
                device::DeviceEvent::Connected(id, model, capabilities) => {
                    if let Some(device) = self
                        .config
                        .routing
                        .devices
                        .iter_mut()
                        .find(|device| device.id == id)
                    {
                        device.baud_rate = device::BAUD_RATE;
                    }
                    self.device_models.insert(id, model);
                    renumber_connected_devices(
                        &mut self.config.routing.devices,
                        &self.device_models,
                    );
                    self.save();
                    self.device_status
                        .insert(id, DeviceStatus::Connected(capabilities));
                    self.select_preferred_mame_device();
                    self.refresh_routing(false);
                    self.suggestion_index = 0;
                    self.update_filter(cx);
                    if self
                        .config
                        .routing
                        .devices
                        .last()
                        .is_some_and(|device| device.id == id)
                    {
                        self.add_empty_device(window, cx);
                    }
                }
                device::DeviceEvent::Disconnected(id) => {
                    self.device_status.remove(&id);
                    self.device_models.remove(&id);
                    self.select_preferred_mame_device();
                    if renumber_connected_devices(
                        &mut self.config.routing.devices,
                        &self.device_models,
                    ) {
                        self.save();
                    }
                    self.refresh_routing(true);
                    self.suggestion_index = 0;
                    self.update_filter(cx);
                }
                device::DeviceEvent::Error(id, error) => {
                    let was_connected = matches!(
                        self.device_status.get(&id),
                        Some(DeviceStatus::Connected(_) | DeviceStatus::Disconnecting)
                    );
                    self.device_status.remove(&id);
                    self.device_models.remove(&id);
                    self.select_preferred_mame_device();
                    if renumber_connected_devices(
                        &mut self.config.routing.devices,
                        &self.device_models,
                    ) {
                        self.save();
                    }
                    self.refresh_routing(was_connected);
                    self.suggestion_index = 0;
                    self.update_filter(cx);
                    let name = self
                        .config
                        .routing
                        .devices
                        .iter()
                        .find(|device| device.id == id)
                        .map_or_else(
                            || format!("Device {id}"),
                            |device| {
                                if device.name.is_empty() {
                                    device.port.clone()
                                } else {
                                    device.name.clone()
                                }
                            },
                        );
                    self.pending_errors.push(error_notification(
                        "NanoDrive connection error",
                        format!("{name}: {error}"),
                    ));
                }
                device::DeviceEvent::Busy(id, error, capabilities) => {
                    self.device_status
                        .insert(id, DeviceStatus::Connected(capabilities));
                    self.select_preferred_mame_device();
                    self.suggestion_index = 0;
                    self.update_filter(cx);
                    self.pending_errors
                        .push(error_notification("NanoDrive connection error", error));
                }
                device::DeviceEvent::Ports(result) => {
                    self.scanning_ports = false;
                    match result {
                        Ok(ports) => {
                            self.available_ports = ports;
                            for port in self.device_ports.values() {
                                port.select.update(cx, |state, cx| {
                                    let selected = state.selected_value().cloned();
                                    let mut items = self.available_ports.clone();
                                    if let Some(selected) = &selected
                                        && !items.contains(selected)
                                    {
                                        items.push(selected.clone());
                                    }
                                    state.set_items(SearchableVec::new(items), window, cx);
                                    if let Some(selected) = selected {
                                        state.set_selected_value(&selected, window, cx);
                                    }
                                });
                            }
                        }
                        Err(error) => self
                            .pending_errors
                            .push(error_notification("Serial port scan error", error)),
                    }
                }
            }
            cx.notify();
        }
    }
}

pub(super) fn device_port(
    id: u64,
    port: &str,
    ports: &[String],
    window: &mut Window,
    cx: &mut Context<AppView>,
) -> DevicePort {
    let mut items = ports.to_vec();
    if !port.is_empty() && !items.iter().any(|item| item == port) {
        items.push(port.to_owned());
    }
    let selected = items.iter().position(|item| item == port);
    let select = cx.new(|cx| {
        SelectState::new(
            SearchableVec::new(items),
            selected.map(IndexPath::new),
            window,
            cx,
        )
        .searchable(true)
    });
    let subscription = cx.subscribe_in(
        &select,
        window,
        move |view: &mut AppView, select, event, window, cx| {
            if let SelectEvent::Confirm(Some(port)) = event {
                let previous = view
                    .config
                    .routing
                    .devices
                    .iter()
                    .find(|device| device.id == id)
                    .map(|device| device.port.clone());
                if view
                    .config
                    .routing
                    .devices
                    .iter()
                    .any(|device| device.id != id && device.port == *port)
                {
                    view.pending_errors.push(error_notification(
                        "NanoDrive port error",
                        "That serial port is already assigned to another box.",
                    ));
                    select.update(cx, |state, cx| match previous {
                        Some(previous) if !previous.is_empty() => {
                            state.set_selected_value(&previous, window, cx)
                        }
                        _ => state.set_selected_index(None, window, cx),
                    });
                } else if let Some(device) = view
                    .config
                    .routing
                    .devices
                    .iter_mut()
                    .find(|device| device.id == id)
                    && device.port != *port
                {
                    device.port = port.clone();
                    view.save();
                }
            }
            cx.notify();
        },
    );
    DevicePort {
        select,
        _subscription: subscription,
    }
}

fn renumber_connected_devices(
    devices: &mut [routing::Device],
    models: &HashMap<u64, String>,
) -> bool {
    let mut counts = HashMap::<&str, usize>::new();
    let mut used = HashSet::new();
    let mut changed = false;
    for device in devices {
        if let Some(model) = models.get(&device.id) {
            let count = counts.entry(model).or_default();
            let name = loop {
                *count += 1;
                let candidate = if *count == 1 {
                    model.clone()
                } else {
                    format!("{model} #{}", *count)
                };
                if !used.contains(&candidate)
                    && (candidate == *model || !models.values().any(|other| other == &candidate))
                {
                    break candidate;
                }
            };
            used.insert(name.clone());
            if device.name != name {
                device.name = name;
                changed = true;
            }
        }
    }
    changed
}

pub(super) fn connection_action(status: Option<&DeviceStatus>) -> (assets::IconName, &'static str) {
    match status {
        Some(DeviceStatus::Connecting) => (assets::IconName::Plug, "Connecting..."),
        Some(DeviceStatus::Connected(_)) => (assets::IconName::Unplug, "Disconnect"),
        Some(DeviceStatus::Disconnecting) => (assets::IconName::Unplug, "Disconnecting..."),
        None => (assets::IconName::Plug, "Connect"),
    }
}

fn preferred_mame_device(
    devices: &[routing::Device],
    statuses: &HashMap<u64, DeviceStatus>,
    models: &HashMap<u64, String>,
) -> Option<u64> {
    let connected = devices
        .iter()
        .filter_map(|device| match statuses.get(&device.id) {
            Some(DeviceStatus::Connected(capabilities)) => Some((device.id, capabilities)),
            _ => None,
        });
    connected
        .clone()
        .find(|(id, capabilities)| {
            models
                .get(id)
                .is_some_and(|model| mame::Plugin::for_device(model, capabilities).is_ok())
        })
        .or_else(|| connected.into_iter().next())
        .map(|(id, _)| id)
}

pub(super) fn can_remove_device(
    id: u64,
    devices: &[routing::Device],
    statuses: &HashMap<u64, DeviceStatus>,
) -> bool {
    devices.len() > 1
        && devices.last().is_some_and(|device| device.id != id)
        && devices.iter().any(|device| device.id == id)
        && !statuses.contains_key(&id)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{
        DeviceStatus, can_remove_device, connection_action, preferred_mame_device,
        renumber_connected_devices,
    };

    #[test]
    fn mame_automatic_selection_prefers_first_compatible_connected_device() {
        let devices: Vec<_> = (1..=3)
            .map(|id| crate::routing::Device {
                id,
                name: format!("NanoDrive {id}"),
                port: format!("port{id}"),
                baud_rate: 115_200,
            })
            .collect();
        let ym2151 = ndsif::CapabilityEntry {
            write_id: 0x54,
            instance: 0,
            page: 0,
            features: 1,
            clock_mode: ndsif::ClockMode::Variable,
            fixed_clock_hz: 0,
        };
        let models = HashMap::from([
            (1, "Other".to_owned()),
            (2, "NanoDrive 8".to_owned()),
            (3, "NanoDrive 8".to_owned()),
        ]);
        let mut statuses = HashMap::new();
        assert_eq!(preferred_mame_device(&devices, &statuses, &models), None);
        statuses.insert(3, DeviceStatus::Connected(vec![ym2151]));
        assert_eq!(preferred_mame_device(&devices, &statuses, &models), Some(3));
        statuses.insert(1, DeviceStatus::Connected(vec![]));
        assert_eq!(preferred_mame_device(&devices, &statuses, &models), Some(3));
        statuses.insert(2, DeviceStatus::Connected(vec![ym2151]));
        assert_eq!(preferred_mame_device(&devices, &statuses, &models), Some(2));
        statuses.remove(&2);
        assert_eq!(preferred_mame_device(&devices, &statuses, &models), Some(3));
        statuses.remove(&3);
        assert_eq!(preferred_mame_device(&devices, &statuses, &models), Some(1));
        statuses.insert(1, DeviceStatus::Disconnecting);
        assert_eq!(preferred_mame_device(&devices, &statuses, &models), None);
    }

    #[test]
    fn connection_action_reflects_device_state() {
        use gpui_kit::assets::IconName;

        assert!(matches!(
            connection_action(None),
            (IconName::Plug, "Connect")
        ));
        assert!(matches!(
            connection_action(Some(&DeviceStatus::Connecting)),
            (IconName::Plug, "Connecting...")
        ));
        assert!(matches!(
            connection_action(Some(&DeviceStatus::Connected(vec![]))),
            (IconName::Unplug, "Disconnect")
        ));
        assert!(matches!(
            connection_action(Some(&DeviceStatus::Disconnecting)),
            (IconName::Unplug, "Disconnecting...")
        ));
    }

    #[test]
    fn device_names_number_only_connected_models_in_box_order() {
        let device = |id, name: &str| crate::routing::Device {
            id,
            name: name.into(),
            port: format!("port{id}"),
            baud_rate: 115_200,
        };
        let mut devices = vec![
            device(1, "NanoDrive8"),
            device(2, "NanoDrive8 #2"),
            device(3, ""),
            device(4, "NanoDrive6"),
        ];
        let mut models = HashMap::from([(3, "NanoDrive8".to_string())]);
        assert!(renumber_connected_devices(&mut devices, &models));
        assert_eq!(devices[2].name, "NanoDrive8");
        assert!(!renumber_connected_devices(&mut devices, &models));
        models.insert(2, "NanoDrive8".into());
        models.insert(4, "NanoDrive6".into());
        assert!(renumber_connected_devices(&mut devices, &models));
        assert_eq!(devices[1].name, "NanoDrive8");
        assert_eq!(devices[2].name, "NanoDrive8 #2");
        assert_eq!(devices[3].name, "NanoDrive6");
        models.remove(&2);
        assert!(renumber_connected_devices(&mut devices, &models));
        assert_eq!(devices[2].name, "NanoDrive8");
        models.insert(1, "NanoDrive8".into());
        assert!(renumber_connected_devices(&mut devices, &models));
        assert_eq!(devices[0].name, "NanoDrive8");
        assert_eq!(devices[2].name, "NanoDrive8 #2");
    }

    #[test]
    fn only_nonterminal_disconnected_boxes_can_be_removed() {
        let device = |id| crate::routing::Device {
            id,
            name: String::new(),
            port: String::new(),
            baud_rate: 115_200,
        };
        let devices = vec![device(1), device(2), device(3)];
        let mut statuses = HashMap::from([(1, DeviceStatus::Connected(vec![]))]);
        assert!(!can_remove_device(1, &devices, &statuses));
        assert!(can_remove_device(2, &devices, &statuses));
        assert!(!can_remove_device(3, &devices, &statuses));
        assert!(!can_remove_device(4, &devices, &statuses));
        statuses.insert(2, DeviceStatus::Connecting);
        assert!(!can_remove_device(2, &devices, &statuses));
        assert!(!can_remove_device(1, &devices[..1], &HashMap::new()));
        statuses.remove(&1);
        assert!(can_remove_device(1, &devices, &statuses));
        let remaining = vec![device(3)];
        assert!(!can_remove_device(3, &remaining, &HashMap::new()));
    }
}
