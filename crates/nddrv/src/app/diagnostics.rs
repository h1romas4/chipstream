use std::path::Path;

use gpui_kit::App;

use super::{AppView, DeviceStatus, SliderValue};
use crate::library::Config;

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
) -> String {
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

fn format_report(config: &Config, context: &Context<'_>) -> String {
    fn path(value: Option<&Path>) -> String {
        value.map_or_else(|| "Not set".into(), |path| path.display().to_string())
    }

    fn device_list(lines: &mut Vec<String>, title: &str, devices: &Devices) {
        lines.push(format!("{title} (when Settings opened):"));
        match devices {
            Err(error) => lines.push(format!("  Unavailable: {error}")),
            Ok(devices) if devices.is_empty() => lines.push("  None".into()),
            Ok(devices) => {
                lines.extend(devices.iter().map(|(id, name)| format!("  {name} [{id}]")));
            }
        }
    }

    let mut lines = vec![
        format!("NDDRV: {}", env!("CARGO_PKG_VERSION")),
        format!(
            "Platform: {} / {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
        format!(
            "Configuration file: {}",
            match &context.config_path {
                Ok(path) => path.clone(),
                Err(error) => format!("Unavailable: {error}"),
            }
        ),
        format!(
            "Configuration status: {}",
            context.persistence_error.unwrap_or("Available")
        ),
        format!("Playback status: {}", context.status),
        format!("Master volume: {:.0}%", context.master_volume),
        format!("Default audio host: {}", context.audio_host),
        format!("Library tracks: {}", context.library_tracks),
        format!("Music folders: {}", config.directories.len()),
        format!("Playlist entries: {}", config.playlist.len()),
        format!(
            "Folders with properties: {}",
            config.folder_properties.len()
        ),
        format!(
            "Metadata language: {:?}",
            config.general.vgm_metadata_language
        ),
        format!(
            "YM2608 rhythm ROM: {}",
            path(config.general.ym2608_rhythm_rom.as_deref())
        ),
        format!(
            "MAME directory: {}",
            path(config.general.mame_home.as_deref())
        ),
        format!("Play count: {}", config.playback.loop_count),
        format!("Fade out: {} ms", config.playback.fadeout_millis),
        format!("Start delay: {} ms", config.playback.start_delay_millis),
        format!(
            "Emulation output: {}",
            config
                .audio_output_device
                .as_deref()
                .unwrap_or("System default")
        ),
        format!(
            "Emulation sample rate: {}",
            config
                .audio_sample_rate
                .map_or_else(|| "Device default".into(), |rate| format!("{rate} Hz"))
        ),
        format!("Recording enabled: {}", config.recording.enabled),
        format!(
            "Recording input: {}",
            config
                .recording
                .input_device
                .as_deref()
                .unwrap_or("System default")
        ),
        format!(
            "Recording sample rate: {}",
            config
                .recording
                .sample_rate
                .map_or_else(|| "Device default".into(), |rate| format!("{rate} Hz"))
        ),
        format!(
            "Recording output folder: {}",
            path(config.recording.output_directory.as_deref())
        ),
        format!("Assign YM2149 to AY8910: {}", config.vgm.ay8910_ym2149),
    ];
    lines.push("Music folder paths:".into());
    if config.directories.is_empty() {
        lines.push("  None".into());
    } else {
        lines.extend(
            config
                .directories
                .iter()
                .map(|directory| format!("  {}", directory.display())),
        );
    }
    lines.push("Folder volume adjustments:".into());
    if !config
        .folder_properties
        .iter()
        .any(|properties| properties.volume_db.is_some())
    {
        lines.push("  None".into());
    } else {
        lines.extend(config.folder_properties.iter().filter_map(|properties| {
            properties
                .volume_db
                .map(|db| format!("  {}: {db:+.1} dB", properties.path.display()))
        }));
    }
    device_list(&mut lines, "Audio output devices", context.output_devices);
    device_list(&mut lines, "Audio input devices", context.input_devices);
    lines.push("NanoDrive devices:".into());
    if context.nanodrive.is_empty() {
        lines.push("  None".into());
    } else {
        lines.extend(context.nanodrive.iter().map(|device| format!("  {device}")));
    }
    lines.push("Current NanoDrive routes:".into());
    if context.routes.is_empty() {
        lines.push("  None".into());
    } else {
        lines.extend(context.routes.iter().map(|route| format!("  {route}")));
    }
    lines.join("\n")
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
        );
        for expected in [
            "Play count: 3",
            "Emulation output: output-id",
            "Recording enabled: true",
            "Speakers [output-id]",
            "Unavailable: device enumeration failed",
            "Configuration status: save failed",
            "Master volume: 50%",
            "Library tracks: 7",
            "ND8 connected",
            "YM2151 -> ND8",
        ] {
            assert!(report.contains(expected), "missing {expected}");
        }
        assert!(report.contains(&format!(
            "Recording output folder: {}",
            config.recording.output_directory.as_ref().unwrap().display()
        )));
        assert!(report.contains(&format!("{}: -6.0 dB", Path::new("/music").display())));
    }
}
