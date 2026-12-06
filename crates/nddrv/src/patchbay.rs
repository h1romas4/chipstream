//! Deterministic patchbay layout and endpoint selection.

use std::collections::HashMap;

use crate::device::DeviceStatus;
use crate::routing::{
    ChipInstance, Device, HardwareChip, RoutingPlan, SOFTWARE_CHIPS, SoftwareTarget, Target,
    software_instances,
};

fn capability_labels(entries: &[ndsif::CapabilityEntry]) -> Vec<String> {
    let mut labels: Vec<_> = entries
        .iter()
        .map(|entry| {
            let name = match entry.write_id {
                0x30 | 0x50 => "SN76489",
                0x51 => "YM2413",
                0x52 | 0x53 => "YM2612",
                0x54 => "YM2151",
                0x55 | 0xa5 => "YM2203",
                0x56 => "YM2608",
                0x58 => "YM2610/B",
                0x5a => "YM3812",
                0x5b => "YM3526",
                0x5c => "Y8950",
                0x5e | 0x5f => "YMF262",
                0xa0 => "AY8910",
                0xd0 => "YMF278B",
                0xb7 => "OKIM6258",
                other => {
                    return format!(
                        "Unknown target 0x{other:02x} #{}",
                        u16::from(entry.instance) + 1
                    );
                }
            };
            format!("{name} #{}", u16::from(entry.instance) + 1)
        })
        .collect();
    labels.sort();
    labels.dedup();
    labels
}

pub const WIDTH: f32 = DEVICE_X + DEVICE_WIDTH + 16.;
pub const SOURCE_X: f32 = 336.;
pub const SOURCE_WIDTH: f32 = DEVICE_WIDTH;
pub const TARGET_X: f32 = 16.;
pub const TARGET_WIDTH: f32 = 232.;
pub const DEVICE_X: f32 = 740.;
pub const DEVICE_WIDTH: f32 = 300.;
pub const HEADER: f32 = 40.;
pub const DEVICE_HEADER: f32 = 104.;
pub const ROW: f32 = 30.;
pub const MAME_SYSTEM_GAP: f32 = 4.;
pub const MAME_OUTPUT_HEADER_HEIGHT: f32 = 20.;
pub const MAME_OUTPUT_MIN_HEIGHT: f32 = 48.;
pub const MAME_DEVICE_BUTTON_HEIGHT: f32 = 28.;
pub const MAME_DEVICE_BUTTON_GAP: f32 = 4.;
pub const MAME_SERVER_HEADER_HEIGHT: f32 = 20.;
pub const MAME_SERVER_ROW_HEIGHT: f32 = 32.;
pub const MAME_DIVIDER_HEIGHT: f32 = 1.;
pub const MAME_VIEW_GAP: f32 = 8.;
pub const MAME_LEFT_CONNECTOR_X: f32 = SOURCE_X;
pub const MAME_RIGHT_CONNECTOR_X: f32 = SOURCE_X + SOURCE_WIDTH;
const GAP: f32 = 16.;

pub fn mame_output_devices_height(device_count: usize) -> f32 {
    let rows = MAME_DEVICE_BUTTON_HEIGHT * device_count as f32
        + MAME_DEVICE_BUTTON_GAP * device_count.saturating_sub(1) as f32;
    MAME_OUTPUT_MIN_HEIGHT.max(rows)
}

pub fn mame_server_connector_y(device_count: usize) -> f32 {
    HEADER
        + MAME_OUTPUT_HEADER_HEIGHT
        + MAME_VIEW_GAP
        + mame_output_devices_height(device_count)
        + MAME_VIEW_GAP
        + MAME_DIVIDER_HEIGHT
        + MAME_VIEW_GAP
        + MAME_SERVER_HEADER_HEIGHT
        + MAME_VIEW_GAP
        + MAME_SERVER_ROW_HEIGHT / 2.
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Hardware(HardwareChip, ChipInstance),
    Software(&'static str, ChipInstance),
}

impl Source {
    fn software_target(self, plan: &RoutingPlan) -> Option<Target> {
        match self {
            Self::Hardware(chip, instance) => Some(
                plan.software_fallback(crate::routing::Source {
                    chip: chip.sequencer_chip(),
                    instance,
                })
                .target,
            ),
            Self::Software(_, _) => None,
        }
    }

    pub fn is_silent(self, plan: &RoutingPlan) -> bool {
        matches!(self.software_target(plan), Some(Target::Silent))
    }

    pub fn label(self) -> String {
        let (name, instance) = match self {
            Self::Hardware(chip, instance) => (chip.name(), instance),
            Self::Software(name, instance) => (name, instance),
        };
        let name = match name {
            "SN76489" => "SN76489 / T6W28",
            "YM2413" => "YM2413 / VRC7",
            "YM2612" => "YM2612 / YM3438",
            "YM2151" => "YM2151 / YM2164",
            "YM2610/B" => "YM2610 / YM2610B",
            "K051649" => "K051649 / K052539",
            _ => name,
        };
        format!("{name} #{}", instance.number() + 1)
    }

    pub fn emulator_label(self, plan: &RoutingPlan) -> String {
        match (self, self.software_target(plan)) {
            (Self::Hardware(_, instance), Some(target)) => match target {
                Target::Software {
                    chip: SoftwareTarget::Ym2149,
                    ..
                } => {
                    format!("YM2149 #{} (assigned)", instance.number() + 1)
                }
                Target::Silent => format!("{} (silent)", self.label()),
                _ => self.label(),
            },
            _ => self.label(),
        }
    }
}

#[derive(Debug)]
pub struct Endpoint {
    pub chip: HardwareChip,
    pub instance: ChipInstance,
    pub y: f32,
    pub available: bool,
}

#[derive(Debug)]
pub struct DeviceBox {
    pub id: u64,
    pub name: String,
    pub connected: bool,
    pub top: f32,
    pub height: f32,
    pub endpoints: Vec<Endpoint>,
    pub extra_labels: Vec<String>,
}

#[derive(Debug)]
pub struct Cable {
    pub source_x: f32,
    pub source_y: f32,
    pub target_x: f32,
    pub target_y: f32,
    pub hardware: bool,
    pub available: bool,
    pub highlighted: bool,
}

#[derive(Debug)]
pub struct Graph {
    pub sources: Vec<Source>,
    pub devices: Vec<DeviceBox>,
    pub cables: Vec<Cable>,
    pub emulator_height: f32,
    pub height: f32,
}

impl Graph {
    pub fn mame_device_cables(
        &self,
        selected_device: Option<u64>,
        chips: &[(HardwareChip, ChipInstance)],
    ) -> Vec<Cable> {
        let connector_y = mame_server_connector_y(
            self.devices
                .iter()
                .filter(|device| device.connected)
                .count(),
        );
        let Some(device) = self
            .devices
            .iter()
            .find(|device| device.connected && Some(device.id) == selected_device)
        else {
            return Vec::new();
        };
        chips
            .iter()
            .filter_map(|(chip, instance)| {
                let endpoint = device
                    .endpoints
                    .iter()
                    .find(|endpoint| endpoint.chip == *chip && endpoint.instance == *instance)?;
                Some(Cable {
                    source_x: MAME_RIGHT_CONNECTOR_X,
                    source_y: connector_y,
                    target_x: DEVICE_X,
                    target_y: endpoint.y + ROW / 2.,
                    hardware: true,
                    available: endpoint.available,
                    highlighted: true,
                })
            })
            .collect()
    }

    pub fn mame_system_cables(
        &self,
        selected_device: Option<u64>,
        connected_systems: &[bool],
        highlighted: bool,
    ) -> Vec<Cable> {
        let connector_y = mame_server_connector_y(
            self.devices
                .iter()
                .filter(|device| device.connected)
                .count(),
        );
        if !connected_systems.iter().any(|connected| *connected)
            || !self
                .devices
                .iter()
                .any(|device| device.connected && Some(device.id) == selected_device)
        {
            return Vec::new();
        }
        connected_systems
            .iter()
            .enumerate()
            .filter(|(_, connected)| **connected)
            .map(|(index, _)| Cable {
                source_x: TARGET_X + TARGET_WIDTH,
                source_y: mame_system_row_y(index) + ROW / 2.,
                target_x: MAME_LEFT_CONNECTOR_X,
                target_y: connector_y,
                hardware: true,
                available: true,
                highlighted,
            })
            .collect()
    }
}

pub fn mame_system_row_y(index: usize) -> f32 {
    HEADER + (ROW + MAME_SYSTEM_GAP) * index as f32
}

pub fn row_y(index: usize) -> f32 {
    HEADER + ROW * index as f32
}

pub fn build(
    devices: &[Device],
    statuses: &HashMap<u64, DeviceStatus>,
    plan: &RoutingPlan,
) -> Graph {
    let sources: Vec<_> = HardwareChip::ALL
        .into_iter()
        .flat_map(|chip| ChipInstance::ALL.map(|instance| Source::Hardware(chip, instance)))
        .chain(SOFTWARE_CHIPS.into_iter().flat_map(|chip| {
            let name = crate::library::Track::chip_name(&chip);
            software_instances(&chip).map(move |instance| Source::Software(name, instance))
        }))
        .collect();
    let emulator_height = HEADER + ROW * sources.len() as f32 + 8.;
    let mut next_top = 0.;
    let mut boxes = Vec::new();
    for device in devices {
        let connected = matches!(statuses.get(&device.id), Some(DeviceStatus::Connected(_)));
        let entries = match statuses.get(&device.id) {
            Some(DeviceStatus::Connected(entries)) => entries.as_slice(),
            _ => &[],
        };
        let endpoints: Vec<_> = HardwareChip::ALL
            .into_iter()
            .flat_map(|chip| ChipInstance::ALL.map(move |instance| (chip, instance)))
            .filter_map(|(chip, instance)| {
                let available = chip.advertised(instance, entries);
                let saved = plan.assignments().iter().any(|assignment| {
                    assignment.target
                        == Target::Hardware {
                            device_id: device.id,
                            chip,
                            instance,
                        }
                });
                (available || saved).then_some((chip, instance, available))
            })
            .enumerate()
            .map(|(index, (chip, instance, available))| Endpoint {
                chip,
                instance,
                y: next_top + DEVICE_HEADER + ROW * index as f32,
                available,
            })
            .collect();
        let mut extra_labels: Vec<_> = capability_labels(entries)
            .into_iter()
            .filter(|label| {
                !endpoints.iter().any(|endpoint| {
                    *label
                        == format!(
                            "{} #{}",
                            endpoint.chip.name(),
                            u16::from(endpoint.instance.number()) + 1
                        )
                })
            })
            .collect();
        if connected && entries.is_empty() {
            extra_labels.push("No chips advertised".into());
        }
        let height = DEVICE_HEADER + ROW * (endpoints.len() + extra_labels.len()) as f32 + 8.;
        boxes.push(DeviceBox {
            id: device.id,
            name: if connected && !device.name.is_empty() {
                device.name.clone()
            } else {
                "NanoDrive".into()
            },
            connected,
            top: next_top,
            height,
            endpoints,
            extra_labels,
        });
        next_top += height + GAP;
    }
    let cables = sources
        .iter()
        .enumerate()
        .map(|(index, source)| {
            let target = match source {
                Source::Hardware(chip, instance) => Some(
                    plan.assignment(&crate::routing::Source {
                        chip: chip.sequencer_chip(),
                        instance: *instance,
                    })
                    .target
                    .clone(),
                ),
                Source::Software(_, _) => None,
            };
            if let Some(Target::Hardware {
                device_id,
                chip,
                instance,
            }) = target
            {
                let endpoint = boxes
                    .iter()
                    .find(|device| device.id == device_id)
                    .and_then(|device| {
                        device
                            .endpoints
                            .iter()
                            .find(|endpoint| endpoint.chip == chip && endpoint.instance == instance)
                    })
                    .expect("validated routes have a device and retained endpoint");
                Cable {
                    source_x: SOURCE_X + SOURCE_WIDTH,
                    source_y: row_y(index) + ROW / 2.,
                    target_x: DEVICE_X,
                    target_y: endpoint.y + ROW / 2.,
                    hardware: true,
                    available: endpoint.available,
                    highlighted: true,
                }
            } else {
                Cable {
                    source_x: SOURCE_X,
                    source_y: row_y(index) + ROW / 2.,
                    target_x: TARGET_X + TARGET_WIDTH,
                    target_y: row_y(index) + ROW / 2.,
                    hardware: false,
                    available: true,
                    highlighted: false,
                }
            }
        })
        .collect();
    Graph {
        sources,
        devices: boxes,
        cables,
        emulator_height,
        height: (next_top - GAP).max(emulator_height),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::{Connection, SessionRouting};

    #[test]
    fn source_labels_include_clock_selected_variants_without_changing_sources() {
        for (chip, label) in [
            (HardwareChip::Sn76489, "SN76489 / T6W28"),
            (HardwareChip::Ym2413, "YM2413 / VRC7"),
            (HardwareChip::Ym2612, "YM2612 / YM3438"),
            (HardwareChip::Ym2151, "YM2151 / YM2164"),
            (HardwareChip::Ym2610b, "YM2610 / YM2610B"),
        ] {
            for instance in ChipInstance::ALL {
                let source = Source::Hardware(chip, instance);
                assert_eq!(
                    source.label(),
                    format!("{label} #{}", instance.number() + 1)
                );
            }
        }
        assert_eq!(
            Source::Software("K051649", ChipInstance::Secondary).label(),
            "K051649 / K052539 #2"
        );
        assert_eq!(
            Source::Software("ES5505", ChipInstance::Primary).label(),
            "ES5505 #1"
        );
        assert_eq!(
            Source::Software("ES5506", ChipInstance::Secondary).label(),
            "ES5506 #2"
        );
        assert_eq!(
            Source::Hardware(HardwareChip::Ym2203, ChipInstance::Primary).label(),
            "YM2203 #1"
        );
    }

    #[test]
    fn capability_labels_deduplicate_pages_and_keep_unknown_targets() {
        let entry = ndsif::CapabilityEntry {
            write_id: 0x54,
            instance: 0,
            page: 0,
            features: 0,
            clock_mode: ndsif::ClockMode::Unknown,
            fixed_clock_hz: 0,
        };
        let entries = [
            entry,
            ndsif::CapabilityEntry { page: 1, ..entry },
            ndsif::CapabilityEntry {
                instance: 1,
                ..entry
            },
            ndsif::CapabilityEntry {
                write_id: 0xff,
                instance: 255,
                ..entry
            },
        ];
        assert_eq!(
            capability_labels(&entries),
            ["Unknown target 0xff #256", "YM2151 #1", "YM2151 #2"]
        );
    }

    fn build(
        devices: &[Device],
        statuses: &HashMap<u64, DeviceStatus>,
        connections: &[Connection],
    ) -> Graph {
        super::build(
            devices,
            statuses,
            &RoutingPlan::new(connections, Default::default()),
        )
    }

    #[test]
    fn ay_emulator_labels_follow_setting() {
        let ay = Source::Hardware(HardwareChip::Ay8910, ChipInstance::Secondary);
        let off = RoutingPlan::new(&[], Default::default());
        let on = RoutingPlan::new(
            &[],
            crate::library::VgmSettings {
                ay8910_ym2149: true,
            },
        );
        assert_eq!(ay.emulator_label(&off), "AY8910 #2");
        assert!(!ay.is_silent(&off));
        assert_eq!(ay.emulator_label(&on), "YM2149 #2 (assigned)");
        let other = Source::Hardware(HardwareChip::Ym2151, ChipInstance::Primary);
        assert_eq!(other.emulator_label(&on), other.label());
    }

    #[test]
    fn compact_device_header_keeps_endpoints_and_cables_aligned() {
        let devices = vec![
            Device {
                id: 1,
                name: "NanoDrive 8".into(),
                port: "port1".into(),
                baud_rate: 115_200,
            },
            Device {
                id: 2,
                name: "NanoDrive 6.1".into(),
                port: "port2".into(),
                baud_rate: 115_200,
            },
        ];
        let entry = ndsif::CapabilityEntry {
            write_id: 0x54,
            instance: 0,
            page: 0,
            features: 0,
            clock_mode: ndsif::ClockMode::Variable,
            fixed_clock_hz: 0,
        };
        let statuses = HashMap::from([
            (
                1,
                DeviceStatus::Connected(vec![
                    entry,
                    ndsif::CapabilityEntry {
                        write_id: 0xb7,
                        ..entry
                    },
                ]),
            ),
            (2, DeviceStatus::Connected(vec![])),
        ]);
        let routes = [Connection {
            chip: HardwareChip::Ym2151,
            source: ChipInstance::Primary,
            device_id: 1,
            target: ChipInstance::Primary,
        }];
        let graph = build(&devices, &statuses, &routes);
        let first = &graph.devices[0];
        assert_eq!(first.endpoints.len(), 2);
        assert_eq!(first.endpoints[0].y, 104.);
        assert_eq!(first.endpoints[1].y, 134.);
        assert_eq!(first.height, 172.);
        assert_eq!(graph.devices[1].top, 188.);
        assert_eq!(graph.devices[1].extra_labels, ["No chips advertised"]);
        let cable = graph.cables.iter().find(|cable| cable.hardware).unwrap();
        assert_eq!(cable.target_y, first.endpoints[0].y + ROW / 2.);
        let mame_cables =
            graph.mame_device_cables(Some(1), &[(HardwareChip::Ym2151, ChipInstance::Primary)]);
        assert_eq!(mame_cables.len(), 1);
        assert_eq!(MAME_LEFT_CONNECTOR_X, SOURCE_X);
        assert_eq!(MAME_RIGHT_CONNECTOR_X, SOURCE_X + SOURCE_WIDTH);
        assert_eq!(mame_cables[0].source_x, MAME_RIGHT_CONNECTOR_X);
        assert_eq!(mame_cables[0].source_y, mame_server_connector_y(2));
        assert_eq!(mame_cables[0].source_y, 189.);
        assert_eq!(mame_cables[0].target_x, DEVICE_X);
        assert_eq!(mame_cables[0].target_y, first.endpoints[0].y + ROW / 2.);
        assert!(mame_cables[0].highlighted);
        assert!(graph.mame_device_cables(None, &[]).is_empty());
        assert!(graph.mame_device_cables(Some(3), &[]).is_empty());
        assert!(
            graph
                .mame_device_cables(Some(2), &[(HardwareChip::Ym2151, ChipInstance::Primary)])
                .is_empty()
        );
        let system_cables = graph.mame_system_cables(Some(1), &[true, true, false], false);
        assert_eq!(system_cables.len(), 2);
        assert!(system_cables.iter().all(|cable| !cable.highlighted));
        assert_eq!(system_cables[0].source_x, TARGET_X + TARGET_WIDTH);
        assert_eq!(system_cables[0].source_y, HEADER + ROW / 2.);
        assert_eq!(
            system_cables[1].source_y,
            HEADER + ROW + MAME_SYSTEM_GAP + ROW / 2.
        );
        assert_eq!(system_cables[0].target_x, MAME_LEFT_CONNECTOR_X);
        assert_eq!(system_cables[0].target_y, mame_server_connector_y(2));
        assert_eq!(system_cables[0].target_y, 189.);
        let active_system_cables = graph.mame_system_cables(Some(1), &[true, true, false], true);
        assert!(active_system_cables.iter().all(|cable| cable.highlighted));
        let nd7_systems: Vec<_> = crate::mame::Plugin::all_systems()
            .iter()
            .map(|system| {
                crate::mame::Plugin::NanoDrive7
                    .supported_systems()
                    .contains(system)
            })
            .collect();
        let nd7_cables = graph.mame_system_cables(Some(1), &nd7_systems, true);
        assert_eq!(nd7_cables.len(), 8);
        assert_eq!(nd7_cables[0].source_y, mame_system_row_y(2) + ROW / 2.);
        assert_eq!(nd7_cables[1].source_y, mame_system_row_y(3) + ROW / 2.);
        assert_ne!(nd7_cables[0].source_y, nd7_cables[1].source_y);
        let nd8_system_cables = graph.mame_system_cables(Some(1), &[false, false, true], false);
        assert_eq!(nd8_system_cables.len(), 1);
        assert_eq!(
            nd8_system_cables[0].source_y,
            HEADER + 2. * (ROW + MAME_SYSTEM_GAP) + ROW / 2.
        );
        assert!(
            graph
                .mame_system_cables(Some(1), &[false, false, false], false)
                .is_empty()
        );
        assert!(
            graph
                .mame_system_cables(None, &[true, true], false)
                .is_empty()
        );
        assert!(
            graph
                .mame_system_cables(Some(3), &[true, true], false)
                .is_empty()
        );
        let disconnected = build(&devices, &HashMap::new(), &routes);
        assert!(
            disconnected
                .mame_device_cables(Some(1), &[(HardwareChip::Ym2151, ChipInstance::Primary)])
                .is_empty()
        );
        assert!(
            disconnected
                .mame_system_cables(Some(1), &[true, true], false)
                .is_empty()
        );
    }

    #[test]
    fn mame_server_connector_tracks_output_device_rows() {
        assert_eq!(mame_output_devices_height(0), 48.);
        assert_eq!(mame_output_devices_height(1), 48.);
        assert_eq!(mame_output_devices_height(2), 60.);
        assert_eq!(mame_server_connector_y(0), 177.);
        assert_eq!(mame_server_connector_y(1), 177.);
        assert_eq!(mame_server_connector_y(2), 189.);
    }

    #[test]
    fn offline_device_names_do_not_show_stale_models_or_ports() {
        let devices = vec![
            Device {
                id: 1,
                name: "NanoDrive 7 #2".into(),
                port: "port1".into(),
                baud_rate: 115_200,
            },
            Device {
                id: 2,
                name: "NanoDrive 7 #2".into(),
                port: "port2".into(),
                baud_rate: 115_200,
            },
            Device {
                id: 3,
                name: String::new(),
                port: "port3".into(),
                baud_rate: 115_200,
            },
        ];
        let statuses = HashMap::from([(2, DeviceStatus::Connected(vec![]))]);
        let graph = build(&devices, &statuses, &[]);
        assert_eq!(graph.devices[0].name, "NanoDrive");
        assert_eq!(graph.devices[1].name, "NanoDrive 7 #2");
        assert_eq!(graph.devices[2].name, "NanoDrive");

        let graph = build(&devices, &HashMap::new(), &[]);
        assert!(
            graph
                .devices
                .iter()
                .all(|device| device.name == "NanoDrive")
        );
    }

    #[test]
    fn saved_offline_endpoints_and_default_cables_remain_visible() {
        let devices = vec![Device {
            id: 1,
            name: "Drive".into(),
            port: "port".into(),
            baud_rate: 115_200,
        }];
        let routes = vec![Connection {
            chip: HardwareChip::Ym2151,
            source: ChipInstance::Secondary,
            device_id: 1,
            target: ChipInstance::Primary,
        }];
        let graph = build(&devices, &HashMap::new(), &routes);
        assert_eq!(
            graph.sources.len(),
            HardwareChip::ALL.len() * 2
                + SOFTWARE_CHIPS
                    .iter()
                    .map(|chip| software_instances(chip).count())
                    .sum::<usize>()
        );
        assert_eq!(graph.devices[0].endpoints.len(), 1);
        assert!(!graph.devices[0].endpoints[0].available);
        assert_eq!(graph.cables.iter().filter(|c| c.hardware).count(), 1);
        let cable = graph.cables.iter().find(|c| c.hardware).unwrap();
        assert!(!cable.available);
        assert_eq!(cable.source_x, SOURCE_X + SOURCE_WIDTH);
        assert_eq!(cable.target_x, DEVICE_X);
        assert_eq!(cable.target_y, graph.devices[0].endpoints[0].y + ROW / 2.);
        assert_eq!(graph.devices[0].top, 0.);
        assert_eq!(graph.height, graph.emulator_height);
        assert!(
            graph
                .cables
                .iter()
                .filter(|c| !c.hardware)
                .all(|c| c.source_x == SOURCE_X && c.target_x == TARGET_X + TARGET_WIDTH)
        );
    }

    #[test]
    fn advertised_endpoints_are_deduplicated_and_keep_instances() {
        let device = Device {
            id: 1,
            name: "Drive".into(),
            port: "port".into(),
            baud_rate: 115_200,
        };
        let entry = ndsif::CapabilityEntry {
            write_id: 0x54,
            instance: 0,
            page: 0,
            features: 0,
            clock_mode: ndsif::ClockMode::Variable,
            fixed_clock_hz: 0,
        };
        let statuses = HashMap::from([(
            1,
            DeviceStatus::Connected(vec![
                entry,
                ndsif::CapabilityEntry { page: 1, ..entry },
                ndsif::CapabilityEntry {
                    instance: 1,
                    ..entry
                },
            ]),
        )]);
        let graph = build(&[device], &statuses, &[]);
        assert_eq!(graph.devices[0].endpoints.len(), 2);
        assert!(
            graph.devices[0]
                .endpoints
                .iter()
                .all(|endpoint| endpoint.available)
        );
        assert!(graph.cables.iter().all(|cable| !cable.hardware));
    }

    #[test]
    fn nd7_aliases_and_ay_are_not_shown_as_unknown_or_duplicates() {
        let device = Device {
            id: 1,
            name: "NanoDrive 7".into(),
            port: "port".into(),
            baud_rate: 115_200,
        };
        let entry = ndsif::CapabilityEntry {
            write_id: 0x55,
            instance: 0,
            page: 0,
            features: 0,
            clock_mode: ndsif::ClockMode::Variable,
            fixed_clock_hz: 0,
        };
        let entries = vec![
            entry,
            ndsif::CapabilityEntry {
                instance: 1,
                ..entry
            },
            ndsif::CapabilityEntry {
                write_id: 0xa5,
                instance: 1,
                ..entry
            },
            ndsif::CapabilityEntry {
                write_id: 0x5e,
                ..entry
            },
            ndsif::CapabilityEntry {
                write_id: 0x5f,
                page: 1,
                ..entry
            },
            ndsif::CapabilityEntry {
                write_id: 0xa0,
                ..entry
            },
            ndsif::CapabilityEntry {
                write_id: 0xa0,
                instance: 1,
                ..entry
            },
        ];
        let graph = build(
            &[device],
            &HashMap::from([(1, DeviceStatus::Connected(entries))]),
            &[],
        );
        assert_eq!(graph.devices[0].endpoints.len(), 5);
        assert!(graph.devices[0].extra_labels.is_empty());
    }

    #[test]
    fn nd6_ym2612_page_one_is_grouped_with_primary_endpoint() {
        let device = Device {
            id: 1,
            name: "NanoDrive 6.1".into(),
            port: "port".into(),
            baud_rate: 115_200,
        };
        let page_zero = ndsif::CapabilityEntry {
            write_id: 0x52,
            instance: 0,
            page: 0,
            features: 0,
            clock_mode: ndsif::ClockMode::Variable,
            fixed_clock_hz: 0,
        };
        let page_one = ndsif::CapabilityEntry {
            write_id: 0x53,
            page: 1,
            ..page_zero
        };
        let entries = vec![page_zero, page_one];
        let mut routing = SessionRouting::default();
        routing.refresh(
            std::slice::from_ref(&device),
            &HashMap::from([(1, entries.clone())]),
        );
        let graph = build(
            std::slice::from_ref(&device),
            &HashMap::from([(1, DeviceStatus::Connected(entries))]),
            routing.connections(),
        );
        assert_eq!(graph.devices[0].endpoints.len(), 1);
        assert_eq!(graph.devices[0].endpoints[0].chip, HardwareChip::Ym2612);
        assert!(graph.devices[0].extra_labels.is_empty());
        assert_eq!(
            graph.cables.iter().filter(|cable| cable.hardware).count(),
            1
        );

        let graph = build(
            &[device],
            &HashMap::from([(1, DeviceStatus::Connected(vec![page_one]))]),
            &[],
        );
        assert!(graph.devices[0].endpoints.is_empty());
        assert_eq!(graph.devices[0].extra_labels, ["YM2612 #1"]);
    }

    #[test]
    fn connected_device_shows_unrouteable_and_empty_capabilities() {
        let device = Device {
            id: 1,
            name: "Drive".into(),
            port: "port".into(),
            baud_rate: 115_200,
        };
        let entry = ndsif::CapabilityEntry {
            write_id: 0xff,
            instance: 0,
            page: 0,
            features: 0,
            clock_mode: ndsif::ClockMode::Variable,
            fixed_clock_hz: 0,
        };
        let graph = build(
            std::slice::from_ref(&device),
            &HashMap::from([(1, DeviceStatus::Connected(vec![entry]))]),
            &[],
        );
        assert_eq!(graph.devices[0].extra_labels, ["Unknown target 0xff #1"]);
        let graph = build(
            &[device],
            &HashMap::from([(1, DeviceStatus::Connected(vec![]))]),
            &[],
        );
        assert_eq!(graph.devices[0].extra_labels, ["No chips advertised"]);
    }

    #[test]
    fn two_device_routes_reassign_after_disconnect() {
        let devices = vec![
            Device {
                id: 1,
                name: "One".into(),
                port: "one".into(),
                baud_rate: 115_200,
            },
            Device {
                id: 2,
                name: "Two".into(),
                port: "two".into(),
                baud_rate: 115_200,
            },
        ];
        let entry = ndsif::CapabilityEntry {
            write_id: 0x54,
            instance: 0,
            page: 0,
            features: 0,
            clock_mode: ndsif::ClockMode::Variable,
            fixed_clock_hz: 0,
        };
        let mut statuses = HashMap::from([
            (1, DeviceStatus::Connected(vec![entry])),
            (2, DeviceStatus::Connected(vec![entry])),
        ]);
        let mut routing = SessionRouting::default();
        let available = HashMap::from([(1, vec![entry]), (2, vec![entry])]);
        routing.refresh(&devices, &available);
        let graph = build(&devices, &statuses, routing.connections());
        let hardware: Vec<_> = graph.cables.iter().filter(|c| c.hardware).collect();
        assert_eq!(hardware.len(), 2);
        assert!(hardware.iter().all(|c| c.available));
        assert_eq!(graph.devices[0].top, 0.);
        assert_eq!(graph.devices[1].top, graph.devices[0].height + GAP);
        assert_eq!(hardware[0].target_x, DEVICE_X);
        assert_eq!(hardware[1].target_x, DEVICE_X);
        assert_ne!(hardware[0].target_y, hardware[1].target_y);
        statuses.remove(&1);
        routing.reset(&devices, &HashMap::from([(2, vec![entry])]));
        let restored = build(&devices, &statuses, routing.connections());
        assert_eq!(restored.cables.iter().filter(|c| c.hardware).count(), 1);
        assert!(restored.cables.iter().all(|c| c.available));
    }

    #[test]
    fn device_column_extends_graph_when_it_exceeds_emulator_height() {
        let devices: Vec<_> = (0..24)
            .map(|id| Device {
                id,
                name: format!("Drive {id}"),
                port: format!("port{id}"),
                baud_rate: 115_200,
            })
            .collect();
        let graph = build(&devices, &HashMap::new(), &[]);
        let last = graph.devices.last().unwrap();
        assert!(graph.height > graph.emulator_height);
        assert_eq!(graph.height, last.top + last.height);
        let (target_x, target_width, source_x, source_width, device_x) =
            std::hint::black_box((TARGET_X, TARGET_WIDTH, SOURCE_X, SOURCE_WIDTH, DEVICE_X));
        assert!(target_x + target_width < source_x);
        assert!(source_x + source_width < device_x);
        assert_eq!(SOURCE_WIDTH, DEVICE_WIDTH);
        assert_eq!(DEVICE_X + DEVICE_WIDTH + 16., WIDTH);
    }
}
