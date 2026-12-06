use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use soundlog::vgm::header::VgmHeader;

use crate::library;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdvancedSearch {
    pub version: Option<u32>,
    pub volume_modifier_nonzero: bool,
    pub sn76489_flags: Option<bool>,
    pub ay8910_flags: Option<bool>,
    pub ym2203_ay_flags: Option<bool>,
    pub ym2608_ay_flags: Option<bool>,
    pub okim6258_flags: Option<bool>,
    pub k054539_flags: Option<bool>,
    pub t6w28: Option<bool>,
    pub vrc7: Option<bool>,
    pub ym3438: Option<bool>,
    pub ym2164: Option<bool>,
    pub ym2610b: Option<bool>,
    pub ym3812_stereo: Option<bool>,
    pub fds: Option<bool>,
    pub upd7759_slave: Option<bool>,
    pub okim6295_pin7_high: Option<bool>,
    pub k052539: Option<bool>,
    pub es5506: Option<bool>,
    pub c352_disable_rear: Option<bool>,
    pub ym2612_clock_reused: bool,
    pub ym2151_clock_reused: bool,
    pub extra_clocks: Option<bool>,
    pub extra_volumes: Option<bool>,
}

impl AdvancedSearch {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    pub fn matches_path(&self, path: &Path) -> Result<bool> {
        if library::track_format(path) != "VGM" {
            return Ok(false);
        }
        let bytes = library::read_track(path)?;
        let header = VgmHeader::from_bytes(&bytes).context("invalid VGM header")?;
        if self
            .version
            .is_some_and(|version| version != header.version)
            || (self.volume_modifier_nonzero && header.volume_modifier == 0)
        {
            return Ok(false);
        }
        let misc = header.misc();
        let option_matches = |expected: Option<bool>, actual: Option<bool>| {
            expected.is_none_or(|expected| actual == Some(expected))
        };
        let flag_matches = |expected: Option<bool>, clock: u32, actual: Option<bool>| {
            expected.is_none() || (library::chip_clock_active(clock) && actual == expected)
        };
        if !flag_matches(
            self.sn76489_flags,
            header.sn76489_clock,
            Some(u8::from(header.sn76489_flags) != 0),
        ) || !flag_matches(
            self.ay8910_flags,
            header.ay8910_clock,
            Some(u8::from(header.ay8910_flags) != 0),
        ) || !flag_matches(
            self.ym2203_ay_flags,
            header.ym2203_clock,
            Some(u8::from(header.ym2203_ay8910_flags) != 0),
        ) || !flag_matches(
            self.ym2608_ay_flags,
            header.ym2608_clock,
            Some(u8::from(header.ym2608_ay8910_flags) != 0),
        ) || !flag_matches(
            self.okim6258_flags,
            header.okim6258_clock,
            Some(u8::from(header.okim6258_flags) != 0),
        ) || !flag_matches(
            self.k054539_flags,
            header.k054539_clock,
            Some(u8::from(header.k054539_flags) != 0),
        ) || !flag_matches(self.t6w28, header.sn76489_clock, misc.t6w28_detected)
            || !flag_matches(self.vrc7, header.ym2413_clock, misc.vrc7_detected)
            || !flag_matches(self.ym3438, header.ym2612_clock, misc.ym3438_detected)
            || !flag_matches(self.ym2164, header.ym2151_clock, misc.ym2164_detected)
            || !flag_matches(self.ym2610b, header.ym2610b_clock, misc.ym2610b_detected)
            || !flag_matches(self.ym3812_stereo, header.ym3812_clock, misc.ym3812_stereo)
            || !flag_matches(self.fds, header.nes_apu_clock, misc.fds_detected)
            || !flag_matches(self.upd7759_slave, header.upd7759_clock, misc.upd7759_slave)
            || !flag_matches(
                self.okim6295_pin7_high,
                header.okim6295_clock,
                misc.okim6295_pin7_high,
            )
            || !flag_matches(self.k052539, header.k051649_clock, misc.k052539_detected)
            || !flag_matches(self.es5506, header.es5506_clock, misc.is_es5506)
            || !flag_matches(
                self.c352_disable_rear,
                header.c352_clock,
                misc.c352_disable_rear,
            )
            || (self.ym2612_clock_reused
                && !misc
                    .use_ym2413_clock_for_ym2612
                    .is_some_and(|clock| clock != 0))
            || (self.ym2151_clock_reused
                && !misc
                    .use_ym2413_clock_for_ym2151
                    .is_some_and(|clock| clock != 0))
        {
            return Ok(false);
        }
        if self.extra_clocks.is_some() || self.extra_volumes.is_some() {
            let extra = header
                .extra_header_from_bytes(&bytes)
                .context("invalid VGM extra header")?;
            if !option_matches(
                self.extra_clocks,
                Some(
                    extra
                        .as_ref()
                        .is_some_and(|extra| !extra.chip_clocks.is_empty()),
                ),
            ) || !option_matches(
                self.extra_volumes,
                Some(
                    extra
                        .as_ref()
                        .is_some_and(|extra| !extra.chip_volumes.is_empty()),
                ),
            ) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;

    use flate2::{Compression, write::GzEncoder};
    use soundlog::chip::Chip;
    use soundlog::vgm::VgmBuilder;
    use soundlog::vgm::command::Instance;
    use soundlog::vgm::header::{ChipClock, ChipId, ChipVolume, VgmExtraHeader};

    use super::*;

    #[test]
    fn filters_nonzero_volume_modifier_in_vgm_and_vgz() {
        let directory = tempfile::tempdir().unwrap();
        let conditions = AdvancedSearch {
            volume_modifier_nonzero: true,
            ..Default::default()
        };
        assert!(!conditions.is_empty());
        let restored: AdvancedSearch =
            serde_json::from_slice(&serde_json::to_vec(&conditions).unwrap()).unwrap();
        assert_eq!(restored, conditions);
        assert!(
            !serde_json::from_str::<AdvancedSearch>("{}")
                .unwrap()
                .volume_modifier_nonzero
        );

        for raw in [0, 0x01, 0x20, 0xc1, 0xe0] {
            let mut document = VgmBuilder::new().finalize();
            document.header.version = 0x171;
            document.header.volume_modifier = raw;
            let bytes = Vec::<u8>::try_from(document).unwrap();
            for extension in ["vgm", "vgz"] {
                let path = directory.path().join(format!("volume.{extension}"));
                let data = if extension == "vgz" {
                    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
                    encoder.write_all(&bytes).unwrap();
                    encoder.finish().unwrap()
                } else {
                    bytes.clone()
                };
                fs::write(&path, data).unwrap();
                assert!(AdvancedSearch::default().matches_path(&path).unwrap());
                assert_eq!(conditions.matches_path(&path).unwrap(), raw != 0);
                assert!(
                    !AdvancedSearch {
                        volume_modifier_nonzero: true,
                        version: Some(0x170),
                        ..Default::default()
                    }
                    .matches_path(&path)
                    .unwrap()
                );
            }
        }
        assert!(
            !conditions
                .matches_path(&directory.path().join("song.mdx"))
                .unwrap()
        );
    }

    #[test]
    fn volume_modifier_search_respects_legacy_header_boundaries() {
        use soundlog::vgm::command::WaitSamples;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("legacy.vgm");
        let conditions = AdvancedSearch {
            volume_modifier_nonzero: true,
            ..Default::default()
        };
        let mut document = VgmBuilder::new().finalize();
        document.header.version = 0x171;
        document.header.volume_modifier = 0x20;
        let mut bytes = Vec::<u8>::try_from(document).unwrap();
        bytes[8..12].copy_from_slice(&0x150_u32.to_le_bytes());
        fs::write(&path, bytes).unwrap();
        assert!(conditions.matches_path(&path).unwrap());

        let mut builder = VgmBuilder::new();
        for _ in 0..50 {
            builder.add_vgm_command(WaitSamples(123));
        }
        let mut document = builder.finalize();
        document.header.version = 0x150;
        document.header.data_offset = 0x0c;
        let bytes = Vec::<u8>::try_from(document).unwrap();
        assert_ne!(bytes[0x7c], 0);
        fs::write(&path, bytes).unwrap();
        assert!(!conditions.matches_path(&path).unwrap());
    }

    #[test]
    fn clock_flag_conditions_require_active_chip_and_match_main_header_state() {
        type Condition = fn(&mut AdvancedSearch) -> &mut Option<bool>;
        type Clock = fn(&mut VgmHeader) -> &mut u32;
        let cases: [(Condition, Clock); 12] = [
            (|s| &mut s.t6w28, |h| &mut h.sn76489_clock),
            (|s| &mut s.vrc7, |h| &mut h.ym2413_clock),
            (|s| &mut s.ym3438, |h| &mut h.ym2612_clock),
            (|s| &mut s.ym2164, |h| &mut h.ym2151_clock),
            (|s| &mut s.ym2610b, |h| &mut h.ym2610b_clock),
            (|s| &mut s.ym3812_stereo, |h| &mut h.ym3812_clock),
            (|s| &mut s.fds, |h| &mut h.nes_apu_clock),
            (|s| &mut s.upd7759_slave, |h| &mut h.upd7759_clock),
            (|s| &mut s.okim6295_pin7_high, |h| &mut h.okim6295_clock),
            (|s| &mut s.k052539, |h| &mut h.k051649_clock),
            (|s| &mut s.es5506, |h| &mut h.es5506_clock),
            (|s| &mut s.c352_disable_rear, |h| &mut h.c352_clock),
        ];
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("flags.vgm");
        for (condition, clock) in cases {
            for (raw, actual) in [
                (0, None),
                (4_000_000, Some(false)),
                (0x8000_0000 | 4_000_000, Some(true)),
                (0x8000_0000, None),
                (0x4000_0000, None),
                (0xc000_0000 | 4_000_000, Some(true)),
            ] {
                let mut document = VgmBuilder::new().finalize();
                document.header.version = 0x171;
                *clock(&mut document.header) = raw;
                fs::write(&path, Vec::<u8>::try_from(document).unwrap()).unwrap();
                for expected in [None, Some(false), Some(true)] {
                    let mut search = AdvancedSearch::default();
                    *condition(&mut search) = expected;
                    assert_eq!(
                        search.matches_path(&path).unwrap(),
                        expected.is_none() || expected == actual,
                        "raw={raw:#x}, expected={expected:?}"
                    );
                    let restored: AdvancedSearch =
                        serde_json::from_slice(&serde_json::to_vec(&search).unwrap()).unwrap();
                    assert_eq!(restored, search);
                }
            }
        }
    }

    #[test]
    fn dedicated_flag_conditions_require_active_chip_and_match_flag_byte() {
        type Condition = fn(&mut AdvancedSearch) -> &mut Option<bool>;
        type Clock = fn(&mut VgmHeader) -> &mut u32;
        type Flag = fn(&mut VgmHeader, u8);
        let cases: [(Condition, Clock, Flag); 6] = [
            (
                |s| &mut s.sn76489_flags,
                |h| &mut h.sn76489_clock,
                |h, raw| h.sn76489_flags = raw.into(),
            ),
            (
                |s| &mut s.ay8910_flags,
                |h| &mut h.ay8910_clock,
                |h, raw| h.ay8910_flags = raw.into(),
            ),
            (
                |s| &mut s.ym2203_ay_flags,
                |h| &mut h.ym2203_clock,
                |h, raw| h.ym2203_ay8910_flags = raw.into(),
            ),
            (
                |s| &mut s.ym2608_ay_flags,
                |h| &mut h.ym2608_clock,
                |h, raw| h.ym2608_ay8910_flags = raw.into(),
            ),
            (
                |s| &mut s.okim6258_flags,
                |h| &mut h.okim6258_clock,
                |h, raw| h.okim6258_flags = raw.into(),
            ),
            (
                |s| &mut s.k054539_flags,
                |h| &mut h.k054539_clock,
                |h, raw| h.k054539_flags = raw.into(),
            ),
        ];
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("flags.vgm");
        for (condition, clock, flag) in cases {
            for (raw_clock, raw_flag, actual) in [
                (0, 0, None),
                (0, 0x80, None),
                (0x8000_0000, 0x01, None),
                (4_000_000, 0, Some(false)),
                (4_000_000, 0x01, Some(true)),
                (0x4000_0000 | 4_000_000, 0x80, Some(true)),
            ] {
                let mut document = VgmBuilder::new().finalize();
                document.header.version = 0x171;
                *clock(&mut document.header) = raw_clock;
                flag(&mut document.header, raw_flag);
                fs::write(&path, Vec::<u8>::try_from(document).unwrap()).unwrap();
                for expected in [None, Some(false), Some(true)] {
                    let mut search = AdvancedSearch::default();
                    *condition(&mut search) = expected;
                    assert_eq!(
                        search.matches_path(&path).unwrap(),
                        expected.is_none() || expected == actual,
                        "clock={raw_clock:#x}, flags={raw_flag:#x}, expected={expected:?}"
                    );
                    let restored: AdvancedSearch =
                        serde_json::from_slice(&serde_json::to_vec(&search).unwrap()).unwrap();
                    assert_eq!(restored, search);
                }
            }
        }
    }

    #[test]
    fn clock_flag_search_combines_conditions_and_ignores_extra_clock_overrides() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("flags.vgz");
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Ym2151, Instance::Primary, 3_579_545);
        builder.register_chip(Chip::Ym2151, Instance::Secondary, 3_579_545);
        builder.set_extra_header(VgmExtraHeader {
            chip_clocks: vec![ChipClock::new(ChipId::Ym2151, 0x8000_0000 | 3_579_545)],
            ..Default::default()
        });
        let mut document = builder.finalize();
        document.header.ym2413_clock = 0x8000_0000 | 3_579_545;
        let bytes = Vec::<u8>::try_from(document).unwrap();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&bytes).unwrap();
        fs::write(&path, encoder.finish().unwrap()).unwrap();

        let mut search = AdvancedSearch {
            vrc7: Some(true),
            ym2164: Some(false),
            ..Default::default()
        };
        assert!(search.matches_path(&path).unwrap());
        search.ym2164 = Some(true);
        assert!(!search.matches_path(&path).unwrap());
        search.ym2164 = None;
        search.vrc7 = Some(false);
        assert!(!search.matches_path(&path).unwrap());
    }

    #[test]
    fn filters_by_exact_version_in_vgm_and_vgz() {
        let directory = tempfile::tempdir().unwrap();
        let mut document = VgmBuilder::new().finalize();
        document.header.version = 0x171;
        let bytes = Vec::<u8>::try_from(document).unwrap();
        for extension in ["vgm", "vgz"] {
            let path = directory.path().join(format!("version.{extension}"));
            let data = if extension == "vgz" {
                let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
                encoder.write_all(&bytes).unwrap();
                encoder.finish().unwrap()
            } else {
                bytes.clone()
            };
            fs::write(&path, data).unwrap();
            for (version, matches) in [(None, true), (Some(0x171), true), (Some(0x170), false)] {
                let conditions = AdvancedSearch {
                    version,
                    extra_clocks: Some(false),
                    ..Default::default()
                };
                assert_eq!(conditions.matches_path(&path).unwrap(), matches);
            }
            assert!(
                !AdvancedSearch {
                    version: Some(0x171),
                    extra_clocks: Some(true),
                    ..Default::default()
                }
                .matches_path(&path)
                .unwrap()
            );
        }
        assert!(
            !AdvancedSearch {
                version: Some(0x171),
                ..Default::default()
            }
            .is_empty()
        );
    }

    #[test]
    fn searches_fresh_vgm_and_vgz_headers() {
        let directory = tempfile::tempdir().unwrap();
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Ym2151, Instance::Primary, 3_579_545);
        builder.register_chip(Chip::Ym2151, Instance::Secondary, 3_579_545);
        builder.register_chip(Chip::NesApu, Instance::Primary, 1_789_773);
        builder.set_extra_header(VgmExtraHeader {
            chip_clocks: vec![ChipClock::new(ChipId::Ym2151, 3_579_545)],
            chip_volumes: vec![ChipVolume::new(ChipId::Ym2151, Instance::Primary, 256)],
            ..Default::default()
        });
        let mut document = builder.finalize();
        document.header.nes_apu_clock |= 0x8000_0000;
        let bytes = Vec::<u8>::try_from(document).unwrap();
        let conditions = AdvancedSearch {
            fds: Some(true),
            extra_clocks: Some(true),
            extra_volumes: Some(true),
            ..Default::default()
        };
        for extension in ["vgm", "vgz"] {
            let path = directory.path().join(format!("track.{extension}"));
            let data = if extension == "vgz" {
                let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
                encoder.write_all(&bytes).unwrap();
                encoder.finish().unwrap()
            } else {
                bytes.clone()
            };
            fs::write(&path, data).unwrap();
            assert!(conditions.matches_path(&path).unwrap());
            let mut without_fds = conditions.clone();
            without_fds.fds = Some(false);
            assert!(!without_fds.matches_path(&path).unwrap());
            for conditions in [
                AdvancedSearch {
                    extra_clocks: Some(false),
                    ..Default::default()
                },
                AdvancedSearch {
                    extra_volumes: Some(false),
                    ..Default::default()
                },
            ] {
                assert!(!conditions.matches_path(&path).unwrap());
            }
        }

        let path = directory.path().join("track.vgm");
        fs::write(
            &path,
            Vec::<u8>::try_from(VgmBuilder::new().finalize()).unwrap(),
        )
        .unwrap();
        assert!(!conditions.matches_path(&path).unwrap());
    }

    #[test]
    fn distinguishes_absent_unknown_and_non_vgm() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("track.vgm");
        fs::write(
            &path,
            Vec::<u8>::try_from(VgmBuilder::new().finalize()).unwrap(),
        )
        .unwrap();
        let absent = AdvancedSearch {
            extra_clocks: Some(false),
            extra_volumes: Some(false),
            ..Default::default()
        };
        assert!(absent.matches_path(&path).unwrap());
        assert!(
            !AdvancedSearch {
                fds: Some(false),
                ..Default::default()
            }
            .matches_path(&path)
            .unwrap()
        );
        assert!(
            !absent
                .matches_path(&directory.path().join("track.mdx"))
                .unwrap()
        );
        fs::write(&path, b"invalid").unwrap();
        assert!(absent.matches_path(&path).is_err());
    }

    #[test]
    fn extra_clock_and_volume_conditions_are_independent() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("extra.vgm");
        for (clocks, volumes) in [(true, false), (false, true)] {
            let mut builder = VgmBuilder::new();
            builder.set_extra_header(VgmExtraHeader {
                chip_clocks: if clocks {
                    vec![ChipClock::new(ChipId::Ym2151, 3_579_545)]
                } else {
                    Vec::new()
                },
                chip_volumes: if volumes {
                    vec![ChipVolume::new(ChipId::Ym2151, Instance::Primary, 256)]
                } else {
                    Vec::new()
                },
                ..Default::default()
            });
            fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
            let conditions = AdvancedSearch {
                extra_clocks: Some(clocks),
                extra_volumes: Some(volumes),
                ..Default::default()
            };
            assert!(conditions.matches_path(&path).unwrap());
        }
    }

    #[test]
    fn persists_conditions_independently_of_the_active_tag() {
        let conditions = AdvancedSearch {
            version: Some(0x171),
            extra_volumes: Some(false),
            ..Default::default()
        };
        let config = library::Config {
            advanced_search: conditions.clone(),
            music_search: None,
            ..Default::default()
        };
        let restored: library::Config =
            serde_json::from_slice(&serde_json::to_vec(&config).unwrap()).unwrap();
        assert_eq!(restored.advanced_search, conditions);
        assert_eq!(restored.music_search, None);
    }

    #[test]
    fn ignores_removed_conditions_when_restoring_settings() {
        let config: library::Config = serde_json::from_value(serde_json::json!({
            "directories": [],
            "playlist": [],
            "advanced_search": {
                "chips": {"YM2151": "TwoOrMore"},
                "extra_header": true,
                "extra_clocks": false,
                "extra_volumes": true
            }
        }))
        .unwrap();
        assert_eq!(config.advanced_search.extra_clocks, Some(false));
        assert_eq!(config.advanced_search.extra_volumes, Some(true));
        assert!(!config.advanced_search.is_empty());
        let serialized = serde_json::to_value(&config.advanced_search).unwrap();
        assert!(serialized.get("chips").is_none());
        assert!(serialized.get("extra_header").is_none());
        let removed_only: AdvancedSearch =
            serde_json::from_value(serde_json::json!({"extra_header": true})).unwrap();
        assert!(removed_only.is_empty());
    }

    #[test]
    fn legacy_clock_reuse_uses_header_interpretation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("legacy.vgm");
        let mut document = VgmBuilder::new().finalize();
        document.header.version = 0x101;
        document.header.ym2413_clock = 7_670_454;
        fs::write(&path, Vec::<u8>::try_from(document).unwrap()).unwrap();
        assert!(
            AdvancedSearch {
                ym2612_clock_reused: true,
                ..Default::default()
            }
            .matches_path(&path)
            .unwrap()
        );
        assert!(
            !AdvancedSearch {
                ym2151_clock_reused: true,
                ..Default::default()
            }
            .matches_path(&path)
            .unwrap()
        );
    }
}
