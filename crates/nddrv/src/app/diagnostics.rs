use std::path::Path;

use gpui_kit::App;

use super::{AppView, DeviceStatus, SliderValue};
use crate::library::Config;
use crate::properties::{Properties, Section};

type Devices = Result<Vec<(String, String)>, String>;

struct Context<'a> {
    config_path: Result<String, String>,
    persistence_error: Option<&'a str>,
    output_devices: &'a Devices,
    input_devices: &'a Devices,
    nanodrive: Vec<String>,
    routes: Vec<String>,
    status: &'a str,
    audio_host: &'a str,
    master_volume: f32,
    library_tracks: usize,
}

pub(super) fn report(
    view: &AppView,
    cx: &App,
    output_devices: &Devices,
    input_devices: &Devices,
) -> Properties {
    let nanodrive = view
        .config
        .routing
        .devices
        .iter()
        .map(|device| {
            let status = match view.device_status.get(&device.id) {
                Some(DeviceStatus::Connecting) => "connecting",
                Some(DeviceStatus::Connected(_)) => "connected",
                Some(DeviceStatus::Disconnecting) => "disconnecting",
                None => "disconnected",
            };
            let model = view
                .device_models
                .get(&device.id)
                .map_or("unknown", String::as_str);
            format!(
                "{} (id {}, port {}, model {}, {})",
                device.name, device.id, device.port, model, status
            )
        })
        .collect();
    let routes = view
        .routing
        .connections()
        .iter()
        .map(|route| {
            format!(
                "{} {:?} -> device {} {:?}",
                route.chip.name(),
                route.source,
                route.device_id,
                route.target
            )
        })
        .collect();
    let master_volume = match view.volume.read(cx).value() {
        SliderValue::Single(value) => value,
        SliderValue::Range(_, _) => unreachable!("master volume is a single slider"),
    };
    format_report(
        &view.config,
        &Context {
            config_path: crate::library::config_path()
                .map(|path| path.display().to_string())
                .map_err(|error| format!("{error:#}")),
            persistence_error: view.persistence_error.as_deref(),
            output_devices,
            input_devices,
            nanodrive,
            routes,
            status: &view.status,
            audio_host: &format!("{:?}", cpal::default_host().id()),
            master_volume,
            library_tracks: view.tracks.len(),
        },
    )
}

fn format_report(config: &Config, context: &Context<'_>) -> Properties {
    fn path(value: Option<&Path>) -> String {
        value.map_or_else(|| "Not set".into(), |path| path.display().to_string())
    }

    fn device_list(title: &str, devices: &Devices) -> Section {
        let mut section = Section::new(format!("{title} (when Settings opened)"));
        match devices {
            Err(error) => section.add("Status", format!("Unavailable: {error}")),
            Ok(devices) if devices.is_empty() => section.add("Status", "None"),
            Ok(devices) => {
                for (id, name) in devices {
                    section.add("Device", format!("{name} [{id}]"));
                }
            }
        }
        section
    }

    let mut general = Section::new("General");
    general.add("NDDRV", env!("CARGO_PKG_VERSION"));
    general.add(
        "Platform",
        format!("{} / {}", std::env::consts::OS, std::env::consts::ARCH),
    );
    general.add(
        "Configuration file",
        match &context.config_path {
            Ok(path) => path.clone(),
            Err(error) => format!("Unavailable: {error}"),
        },
    );
    general.add(
        "Configuration status",
        context.persistence_error.unwrap_or("Available"),
    );
    general.add(
        "Metadata language",
        format!("{:?}", config.general.vgm_metadata_language),
    );
    general.add(
        "YM2608 rhythm ROM",
        path(config.general.ym2608_rhythm_rom.as_deref()),
    );
    general.add("MAME directory", path(config.general.mame_home.as_deref()));

    let mut playback = Section::new("Playback");
    playback.add("Playback status", context.status);
    playback.add("Master volume", format!("{:.0}%", context.master_volume));
    playback.add("Play count", config.playback.loop_count);
    playback.add("Fade out", format!("{} ms", config.playback.fadeout_millis));
    playback.add(
        "Start delay",
        format!("{} ms", config.playback.start_delay_millis),
    );
    playback.add("Assign YM2149 to AY8910", config.vgm.ay8910_ym2149);

    let mut audio = Section::new("Audio");
    audio.add("Default audio host", context.audio_host);
    audio.add(
        "Emulation output",
        config
            .audio_output_device
            .as_deref()
            .unwrap_or("System default"),
    );
    audio.add(
        "Emulation sample rate",
        config
            .audio_sample_rate
            .map_or_else(|| "Device default".into(), |rate| format!("{rate} Hz")),
    );
    audio.add("Recording enabled", config.recording.enabled);
    audio.add(
        "Recording input",
        config
            .recording
            .input_device
            .as_deref()
            .unwrap_or("System default"),
    );
    audio.add(
        "Recording sample rate",
        config
            .recording
            .sample_rate
            .map_or_else(|| "Device default".into(), |rate| format!("{rate} Hz")),
    );
    audio.add(
        "Recording output folder",
        path(config.recording.output_directory.as_deref()),
    );

    let mut library = Section::new("Library");
    library.add("Library tracks", context.library_tracks);
    library.add("Music folders", config.directories.len());
    library.add("Playlist entries", config.playlist.len());
    library.add("Folders with properties", config.folder_properties.len());

    let mut folders = Section::new("Music folder paths");
    if config.directories.is_empty() {
        folders.add("Status", "None");
    } else {
        for directory in &config.directories {
            folders.add("Folder", directory.display());
        }
    }
    let mut adjustments = Section::new("Folder volume adjustments");
    if !config
        .folder_properties
        .iter()
        .any(|properties| properties.volume_db.is_some())
    {
        adjustments.add("Status", "None");
    } else {
        for properties in &config.folder_properties {
            if let Some(db) = properties.volume_db {
                adjustments.add(
                    "Folder",
                    format!("{}: {db:+.1} dB", properties.path.display()),
                );
            }
        }
    }
    let mut devices = Section::new("NanoDrive devices");
    if context.nanodrive.is_empty() {
        devices.add("Status", "None");
    } else {
        for device in &context.nanodrive {
            devices.add("Device", device);
        }
    }
    let mut routes = Section::new("Current NanoDrive routes");
    if context.routes.is_empty() {
        routes.add("Status", "None");
    } else {
        for route in &context.routes {
            routes.add("Route", route);
        }
    }
    Properties {
        sections: vec![
            general,
            playback,
            audio,
            library,
            folders,
            adjustments,
            device_list("Audio output devices", context.output_devices),
            device_list("Audio input devices", context.input_devices),
            devices,
            routes,
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_include_settings_devices_and_enumeration_errors() {
        let mut config = Config::default();
        config.playback.loop_count = 3;
        config.audio_output_device = Some("output-id".into());
        config.recording.enabled = true;
        config.recording.output_directory = Some("/recordings".into());
        config.directories.push("/music".into());
        config.set_folder_volume(Path::new("/music"), -6.0).unwrap();
        let outputs = Ok(vec![("output-id".into(), "Speakers".into())]);
        let inputs = Err("device enumeration failed".into());
        let report = format_report(
            &config,
            &Context {
                config_path: Ok("/config/library.json".into()),
                persistence_error: Some("save failed"),
                output_devices: &outputs,
                input_devices: &inputs,
                nanodrive: vec!["ND8 connected".into()],
                routes: vec!["YM2151 -> ND8".into()],
                status: "Playing",
                audio_host: "Test",
                master_volume: 50.,
                library_tracks: 7,
            },
        )
        .clipboard_text();
        for expected in [
            "Play count: 3",
            "Emulation output: output-id",
            "Recording enabled: true",
            "Device: Speakers [output-id]",
            "Status: Unavailable: device enumeration failed",
            "Configuration status: save failed",
            "Master volume: 50%",
            "Library tracks: 7",
            "ND8 connected",
            "YM2151 -> ND8",
            "[General]",
            "[Playback]",
            "[Audio output devices (when Settings opened)]",
        ] {
            assert!(report.contains(expected), "missing {expected}");
        }
        assert!(report.contains(&format!(
            "Recording output folder: {}",
            config.recording.output_directory.as_ref().unwrap().display()
        )));
        assert!(report.contains(&format!("{}: -6.0 dB", Path::new("/music").display())));
    }

    #[test]
    fn diagnostics_show_empty_lists_and_configuration_errors() {
        let devices = Ok(Vec::new());
        let report = format_report(
            &Config::default(),
            &Context {
                config_path: Err("path unavailable".into()),
                persistence_error: None,
                output_devices: &devices,
                input_devices: &devices,
                nanodrive: Vec::new(),
                routes: Vec::new(),
                status: "Stopped",
                audio_host: "Test",
                master_volume: 100.,
                library_tracks: 0,
            },
        )
        .clipboard_text();
        assert!(report.contains("Configuration file: Unavailable: path unavailable"));
        for section in [
            "Music folder paths",
            "Folder volume adjustments",
            "Audio output devices (when Settings opened)",
            "Audio input devices (when Settings opened)",
            "NanoDrive devices",
            "Current NanoDrive routes",
        ] {
            assert!(report.contains(&format!("[{section}]\nStatus: None")));
        }
    }
}
