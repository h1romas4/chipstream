use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use chipstream::sequencer::Chip;
use soundlog::vgm::command::Instance;

pub const CHIP_COUNT: usize = 22;

pub fn chip_index(chip: &Chip) -> Option<usize> {
    Some(match chip {
        Chip::Ym2151 => 0,
        Chip::Ym2203 => 1,
        Chip::Ym2413 => 2,
        Chip::Ym2608 => 3,
        Chip::Ym2610b => 4,
        Chip::Ym2612 => 5,
        Chip::Ym3526 => 6,
        Chip::Y8950 => 7,
        Chip::Ym3812 => 8,
        Chip::Ymf262 => 9,
        Chip::Ymf278b => 10,
        Chip::Sn76489 => 11,
        Chip::Ay8910 => 12,
        Chip::K051649 => 13,
        Chip::Saa1099 => 14,
        Chip::WonderSwan => 15,
        Chip::Vsu => 16,
        Chip::Ymf271 => 17,
        Chip::Huc6280 => 18,
        Chip::Pokey => 19,
        Chip::GbDmg => 20,
        Chip::NesApu => 21,
        _ => return None,
    })
}

pub fn fm_channels(chip: &Chip) -> Option<u8> {
    Some(match chip {
        Chip::Ym2151 => 8,
        Chip::Ym2203 => 3,
        Chip::Ym2413 | Chip::Ym3526 | Chip::Y8950 | Chip::Ym3812 => 9,
        Chip::Ym2608 | Chip::Ym2610b | Chip::Ym2612 => 6,
        Chip::Ymf262 | Chip::Ymf278b => 18,
        Chip::Ymf271 => 48,
        _ => return None,
    })
}

pub fn tracked_channels(chip: &Chip) -> Option<u8> {
    fm_channels(chip).map(|count| match chip {
        Chip::Ym2203 | Chip::Ym2608 | Chip::Ym2610b => count + 3,
        _ => count,
    })
}

pub fn mask_channels(chip: &Chip) -> Option<u8> {
    match chip {
        Chip::Sn76489 => Some(4),
        Chip::Ay8910 => Some(3),
        Chip::K051649 => Some(5),
        Chip::Saa1099 | Chip::Vsu | Chip::Huc6280 | Chip::NesApu => Some(6),
        Chip::WonderSwan | Chip::Pokey | Chip::GbDmg => Some(4),
        _ => tracked_channels(chip),
    }
}

fn ssg_channel_offset(chip: &Chip) -> Option<u8> {
    match chip {
        Chip::Ym2203 => Some(3),
        Chip::Ym2608 | Chip::Ym2610b => Some(6),
        _ => None,
    }
}

fn instance_index(instance: Instance) -> usize {
    match instance {
        Instance::Primary => 0,
        Instance::Secondary => 1,
    }
}

#[derive(Default)]
struct Source {
    muted: AtomicU64,
    soloed: AtomicU64,
    opl_pairs: AtomicU8,
    rhythm: AtomicBool,
    sn_latch: AtomicU8,
    ymf271_sync: AtomicU32,
}

#[derive(Clone, Copy)]
struct SourceTracking {
    opl_pairs: u8,
    rhythm: bool,
    sn_latch: u8,
    ymf271_sync: u32,
}

pub(crate) struct TrackingSnapshot([[SourceTracking; 2]; CHIP_COUNT]);

#[derive(Default)]
pub struct ChannelMute {
    sources: [[Source; 2]; CHIP_COUNT],
}

impl ChannelMute {
    pub(crate) fn snapshot_tracking(&self) -> TrackingSnapshot {
        TrackingSnapshot(std::array::from_fn(|chip| {
            std::array::from_fn(|instance| {
                let source = &self.sources[chip][instance];
                SourceTracking {
                    opl_pairs: source.opl_pairs.load(Ordering::Acquire),
                    rhythm: source.rhythm.load(Ordering::Acquire),
                    sn_latch: source.sn_latch.load(Ordering::Acquire),
                    ymf271_sync: source.ymf271_sync.load(Ordering::Acquire),
                }
            })
        }))
    }

    pub(crate) fn restore_tracking(&self, snapshot: &TrackingSnapshot) {
        for (source, saved) in self
            .sources
            .iter()
            .flatten()
            .zip(snapshot.0.iter().flatten())
        {
            source.opl_pairs.store(saved.opl_pairs, Ordering::Release);
            source.rhythm.store(saved.rhythm, Ordering::Release);
            source.sn_latch.store(saved.sn_latch, Ordering::Release);
            source
                .ymf271_sync
                .store(saved.ymf271_sync, Ordering::Release);
        }
    }

    pub fn reset_tracking(&self) {
        for source in self.sources.iter().flatten() {
            source.opl_pairs.store(0, Ordering::Release);
            source.rhythm.store(false, Ordering::Release);
            source.sn_latch.store(0, Ordering::Release);
            source.ymf271_sync.store(0, Ordering::Release);
        }
    }

    pub fn copy_selections_from(&self, other: &Self) {
        for (destination, source) in self
            .sources
            .iter()
            .flatten()
            .zip(other.sources.iter().flatten())
        {
            destination
                .muted
                .store(source.muted.load(Ordering::Acquire), Ordering::Release);
            destination
                .soloed
                .store(source.soloed.load(Ordering::Acquire), Ordering::Release);
        }
    }

    fn source(&self, chip: &Chip, instance: Instance) -> Option<&Source> {
        Some(&self.sources[chip_index(chip)?][instance_index(instance)])
    }

    fn channel_mask(source: &Source, chip: &Chip, channel: u8) -> u64 {
        let mut mask = 1_u64 << channel;
        if matches!(chip, Chip::Ymf262 | Chip::Ymf278b) {
            let bank = channel / 9;
            let local = channel % 9;
            if local < 6 {
                let pair = local % 3 + bank * 3;
                if source.opl_pairs.load(Ordering::Acquire) & (1 << pair) != 0 {
                    mask |= 1_u64 << (bank * 9 + (local + 3) % 6);
                }
            }
        } else if *chip == Chip::Ymf271 {
            let group = channel % 12;
            let bank = channel / 12;
            let mode = (source.ymf271_sync.load(Ordering::Acquire) >> (group * 2)) & 3;
            let banks: &[u8] = match (mode, bank) {
                (0, _) => &[0, 1, 2, 3],
                (1, 0 | 2) => &[0, 2],
                (1, _) => &[1, 3],
                (2, 0..=2) => &[0, 1, 2],
                _ => &[],
            };
            for &bank in banks {
                mask |= 1_u64 << (group + bank * 12);
            }
        }
        mask
    }

    pub fn channel_group(&self, chip: &Chip, instance: Instance, channel: u8) -> Option<u64> {
        if mask_channels(chip).is_none_or(|count| channel >= count) {
            return None;
        }
        Some(Self::channel_mask(
            self.source(chip, instance)?,
            chip,
            channel,
        ))
    }

    pub fn is_muted(&self, chip: &Chip, instance: Instance, channel: u8) -> bool {
        let Some(source) = self.source(chip, instance) else {
            return false;
        };
        if mask_channels(chip).is_none_or(|count| channel >= count) {
            return false;
        }
        source.muted.load(Ordering::Acquire) & Self::channel_mask(source, chip, channel) != 0
    }

    pub fn set_muted(&self, chip: &Chip, instance: Instance, channel: u8, muted: bool) -> bool {
        let Some(source) = self.source(chip, instance) else {
            return false;
        };
        if mask_channels(chip).is_none_or(|count| channel >= count) {
            return false;
        }
        let mask = Self::channel_mask(source, chip, channel);
        if muted {
            source.muted.fetch_or(mask, Ordering::AcqRel);
        } else {
            source.muted.fetch_and(!mask, Ordering::AcqRel);
        }
        true
    }

    pub fn is_soloed(&self, chip: &Chip, instance: Instance, channel: u8) -> bool {
        let Some(source) = self.source(chip, instance) else {
            return false;
        };
        if mask_channels(chip).is_none_or(|count| channel >= count) {
            return false;
        }
        source.soloed.load(Ordering::Acquire) & Self::channel_mask(source, chip, channel) != 0
    }

    pub fn set_soloed(&self, chip: &Chip, instance: Instance, channel: u8, soloed: bool) -> bool {
        let Some(source) = self.source(chip, instance) else {
            return false;
        };
        if mask_channels(chip).is_none_or(|count| channel >= count) {
            return false;
        }
        let mask = Self::channel_mask(source, chip, channel);
        if soloed {
            source.soloed.fetch_or(mask, Ordering::AcqRel);
        } else {
            source.soloed.fetch_and(!mask, Ordering::AcqRel);
        }
        true
    }

    pub fn is_effectively_muted(&self, chip: &Chip, instance: Instance, channel: u8) -> bool {
        if self.source(chip, instance).is_none()
            || mask_channels(chip).is_none_or(|count| channel >= count)
        {
            return false;
        }
        let any_solo = self.sources.iter().flatten().any(|source| {
            let soloed = source.soloed.load(Ordering::Acquire);
            let eligible = if source.rhythm.load(Ordering::Acquire) {
                soloed & !(0b111 << 6)
            } else {
                soloed
            };
            eligible != 0
        });
        if any_solo {
            !self.is_soloed(chip, instance, channel)
        } else {
            self.is_muted(chip, instance, channel)
        }
    }

    pub fn paired_channel(&self, chip: &Chip, instance: Instance, channel: u8) -> Option<u8> {
        let source = self.source(chip, instance)?;
        let mask = Self::channel_mask(source, chip, channel) & !(1_u64 << channel);
        (mask != 0).then(|| mask.trailing_zeros() as u8)
    }

    pub fn ymf271_write(&self, instance: Instance, port: u8, register: u8, value: u8) -> u8 {
        if register >= 0x10 || register & 3 == 3 {
            return value;
        }
        let group = (register / 4) * 3 + register % 4;
        if port == 6 {
            if let Some(source) = self.source(&Chip::Ymf271, instance) {
                let shift = group * 2;
                let bits = u32::from(value & 3) << shift;
                source
                    .ymf271_sync
                    .try_update(Ordering::AcqRel, Ordering::Acquire, |sync| {
                        Some((sync & !(3 << shift)) | bits)
                    })
                    .expect("YMF271 sync update always succeeds");
            }
        } else if port < 4 && self.is_effectively_muted(&Chip::Ymf271, instance, group + port * 12)
        {
            return value & !1;
        }
        value
    }

    pub fn rhythm_channel(&self, chip: &Chip, instance: Instance, channel: u8) -> bool {
        (6..=8).contains(&channel)
            && matches!(
                chip,
                Chip::Ym2413
                    | Chip::Ym3526
                    | Chip::Y8950
                    | Chip::Ym3812
                    | Chip::Ymf262
                    | Chip::Ymf278b
            )
            && self
                .source(chip, instance)
                .is_some_and(|source| source.rhythm.load(Ordering::Acquire))
    }

    pub fn opll_write(&self, instance: Instance, register: u8, value: u8) -> u8 {
        let chip = Chip::Ym2413;
        if register == 0x0e
            && let Some(source) = self.source(&chip, instance)
        {
            source.rhythm.store(value & 0x20 != 0, Ordering::Release);
        }
        if (0x20..=0x28).contains(&register) {
            let channel = register - 0x20;
            if !self.rhythm_channel(&chip, instance, channel)
                && self.is_effectively_muted(&chip, instance, channel)
            {
                return value & !0x10;
            }
        }
        value
    }

    pub fn opl_write(
        &self,
        chip: &Chip,
        instance: Instance,
        port: u8,
        register: u8,
        value: u8,
    ) -> u8 {
        if port == 0
            && register == 0xbd
            && let Some(source) = self.source(chip, instance)
        {
            source.rhythm.store(value & 0x20 != 0, Ordering::Release);
        }
        if port == 1
            && register == 0x04
            && let Some(source) = self.source(chip, instance)
        {
            source.opl_pairs.store(value & 0x3f, Ordering::Release);
        }
        if port <= 1 && (0xb0..=0xb8).contains(&register) {
            let channel = port * 9 + register - 0xb0;
            if !self.rhythm_channel(chip, instance, channel)
                && self.is_effectively_muted(chip, instance, channel)
            {
                return value & !0x20;
            }
        }
        value
    }

    pub fn opn_write(
        &self,
        chip: &Chip,
        instance: Instance,
        port: u8,
        register: u8,
        value: u8,
    ) -> u8 {
        if port == 0
            && (0x08..=0x0a).contains(&register)
            && let Some(offset) = ssg_channel_offset(chip)
        {
            let channel = offset + register - 0x08;
            if self.is_effectively_muted(chip, instance, channel) {
                return value & !0x1f;
            }
        }
        if port == 0 && register == 0x28 {
            let local = value & 3;
            let channel = local + if value & 4 != 0 { 3 } else { 0 };
            if local < 3 && self.is_effectively_muted(chip, instance, channel) {
                return value & 0x0f;
            }
        }
        value
    }

    pub fn ay8910_write(&self, instance: Instance, register: u8, value: u8) -> u8 {
        if (0x08..=0x0a).contains(&register)
            && self.is_effectively_muted(&Chip::Ay8910, instance, register - 0x08)
        {
            return value & !0x1f;
        }
        value
    }

    pub fn k051649_write(&self, instance: Instance, port: u8, register: u8, value: u8) -> u8 {
        if port == 2
            && register < 5
            && self.is_effectively_muted(&Chip::K051649, instance, register)
        {
            return value & !0x0f;
        }
        value
    }

    pub fn saa1099_write(&self, instance: Instance, register: u8, value: u8) -> u8 {
        let register = register & 0x1f;
        if register < 6 && self.is_effectively_muted(&Chip::Saa1099, instance, register) {
            return 0;
        }
        value
    }

    pub fn wonderswan_write(&self, instance: Instance, register: u8, value: u8) -> u8 {
        if (0x08..=0x0b).contains(&register)
            && self.is_effectively_muted(&Chip::WonderSwan, instance, register - 0x08)
        {
            return 0;
        }
        value
    }

    pub fn sn76489_write(&self, instance: Instance, value: u8) -> u8 {
        let Some(source) = self.source(&Chip::Sn76489, instance) else {
            return value;
        };
        if value & 0x80 != 0 {
            let channel = (value >> 5) & 3;
            let volume = value & 0x10 != 0;
            source
                .sn_latch
                .store(channel | (u8::from(volume) << 2) | 0x08, Ordering::Release);
            if volume && self.is_effectively_muted(&Chip::Sn76489, instance, channel) {
                return value | 0x0f;
            }
        } else {
            let latch = source.sn_latch.load(Ordering::Acquire);
            if latch & 0x08 != 0
                && latch & 0x04 != 0
                && self.is_effectively_muted(&Chip::Sn76489, instance, latch & 3)
            {
                return value | 0x0f;
            }
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ymf271_masks_follow_sync_modes_and_instances() {
        let chip = Chip::Ymf271;
        let primary = Instance::Primary;
        let secondary = Instance::Secondary;
        for (mode, groups) in [
            (0, [0b1111, 0b1111, 0b1111, 0b1111]),
            (1, [0b0101, 0b1010, 0b0101, 0b1010]),
            (2, [0b0111, 0b0111, 0b0111, 0b1000]),
            (3, [0b0001, 0b0010, 0b0100, 0b1000]),
        ] {
            for bank in 0..4 {
                let mute = ChannelMute::default();
                assert_eq!(mute.ymf271_write(primary, 6, 14, mode), mode);
                let channel = 11 + bank * 12;
                let expected = (0..4).fold(0_u64, |mask, member| {
                    if groups[bank as usize] & (1 << member) != 0 {
                        mask | (1 << (11 + member * 12))
                    } else {
                        mask
                    }
                });
                assert_eq!(mute.channel_group(&chip, primary, channel), Some(expected));
                assert!(mute.set_muted(&chip, primary, channel, true));
                for port in 0..4 {
                    let value = mute.ymf271_write(primary, port, 14, 0xff);
                    assert_eq!(
                        value,
                        if groups[bank as usize] & (1 << port) != 0 {
                            0xfe
                        } else {
                            0xff
                        }
                    );
                    assert_eq!(mute.ymf271_write(secondary, port, 14, 0xff), 0xff);
                    assert_eq!(mute.ymf271_write(primary, port, 13, 0xff), 0xff);
                    assert_eq!(mute.ymf271_write(primary, port, 0x9e, 0xff), 0xff);
                }
                assert_eq!(mute.ymf271_write(primary, 4, 14, 0xff), 0xff);
                assert_eq!(mute.ymf271_write(primary, 6, 15, 0xff), 0xff);
                assert!(!mute.set_muted(&chip, primary, 48, true));
            }
        }
    }

    #[test]
    fn ymf271_solo_and_sync_survive_checkpoint_and_selection_copy() {
        let chip = Chip::Ymf271;
        let instance = Instance::Secondary;
        let mute = ChannelMute::default();
        mute.ymf271_write(instance, 6, 14, 3);
        assert!(mute.set_soloed(&chip, instance, 47, true));
        assert_eq!(mute.ymf271_write(instance, 3, 14, 0xf9), 0xf9);
        assert_eq!(mute.ymf271_write(instance, 2, 14, 0xf9), 0xf8);
        assert_eq!(mute.opn_write(&Chip::Ym2203, instance, 0, 0x28, 0xf0), 0);

        let tracking = mute.snapshot_tracking();
        mute.ymf271_write(instance, 6, 14, 0);
        assert_eq!(
            mute.channel_group(&chip, instance, 47)
                .unwrap()
                .count_ones(),
            4
        );
        mute.restore_tracking(&tracking);
        assert_eq!(mute.channel_group(&chip, instance, 47), Some(1_u64 << 47));
        let copy = ChannelMute::default();
        copy.copy_selections_from(&mute);
        copy.ymf271_write(instance, 6, 14, 3);
        assert!(copy.is_soloed(&chip, instance, 47));
        copy.reset_tracking();
        assert_eq!(
            copy.channel_group(&chip, instance, 47)
                .unwrap()
                .count_ones(),
            4
        );
    }

    #[test]
    fn wavetable_mutes_filter_only_the_selected_channel_and_instance() {
        let mute = ChannelMute::default();
        let primary = Instance::Primary;
        let secondary = Instance::Secondary;
        for (chip, count) in [
            (Chip::K051649, 5),
            (Chip::Saa1099, 6),
            (Chip::WonderSwan, 4),
        ] {
            assert!(!mute.set_muted(&chip, primary, count, true));
            for channel in 0..count {
                assert!(mute.set_muted(&chip, primary, channel, true));
                let filter = |instance, value| match chip {
                    Chip::K051649 => mute.k051649_write(instance, 2, channel, value),
                    Chip::Saa1099 => mute.saa1099_write(instance, channel, value),
                    Chip::WonderSwan => mute.wonderswan_write(instance, 8 + channel, value),
                    _ => unreachable!(),
                };
                assert_eq!(
                    filter(primary, 0xff),
                    if chip == Chip::K051649 { 0xf0 } else { 0 }
                );
                assert_eq!(filter(secondary, 0xff), 0xff);
                assert!(mute.set_muted(&chip, primary, channel, false));
                assert_eq!(filter(primary, 0xff), 0xff);
            }
        }
        assert_eq!(mute.k051649_write(primary, 1, 0, 0xff), 0xff);
        assert_eq!(mute.k051649_write(primary, 2, 5, 0xff), 0xff);
        assert_eq!(mute.wonderswan_write(primary, 0x10, 0xff), 0xff);
        assert!(mute.set_muted(&Chip::Saa1099, primary, 0, true));
        assert_eq!(mute.saa1099_write(primary, 0x20, 0xff), 0);
    }

    #[test]
    fn wavetable_solo_interoperates_with_other_chips() {
        let mute = ChannelMute::default();
        let instance = Instance::Primary;
        assert!(mute.set_soloed(&Chip::Saa1099, instance, 1, true));
        assert_eq!(mute.saa1099_write(instance, 0, 0xff), 0);
        assert_eq!(mute.saa1099_write(instance, 1, 0xff), 0xff);
        assert_eq!(mute.k051649_write(instance, 2, 0, 0xff), 0xf0);
        assert_eq!(mute.wonderswan_write(instance, 8, 0xff), 0);
        assert!(mute.is_effectively_muted(&Chip::Vsu, instance, 0));
        assert!(mute.is_effectively_muted(&Chip::Vsu, instance, 5));
        assert_eq!(mute.ay8910_write(instance, 8, 0x1f), 0);
        assert!(mute.set_soloed(&Chip::Saa1099, instance, 1, false));
        assert!(mute.set_soloed(&Chip::Ym2151, instance, 0, true));
        assert_eq!(mute.saa1099_write(instance, 1, 0xff), 0);
    }

    #[test]
    fn reset_tracking_preserves_selections_and_clears_register_history() {
        let state = ChannelMute::default();
        let instance = Instance::Primary;
        assert!(state.set_muted(&Chip::Sn76489, instance, 0, true));
        assert!(state.set_soloed(&Chip::Ym2413, instance, 6, true));
        state.sn76489_write(instance, 0x90);
        state.opll_write(instance, 0x0e, 0x20);
        state.opl_write(&Chip::Ymf262, instance, 1, 0x04, 1);
        assert!(state.rhythm_channel(&Chip::Ym2413, instance, 6));
        assert_eq!(state.paired_channel(&Chip::Ymf262, instance, 0), Some(3));

        state.reset_tracking();

        assert!(state.is_muted(&Chip::Sn76489, instance, 0));
        assert!(state.is_soloed(&Chip::Ym2413, instance, 6));
        assert!(!state.rhythm_channel(&Chip::Ym2413, instance, 6));
        assert_eq!(state.paired_channel(&Chip::Ymf262, instance, 0), None);
        assert!(state.set_soloed(&Chip::Ym2413, instance, 6, false));
        assert_eq!(state.sn76489_write(instance, 0x04), 0x04);
    }

    #[test]
    fn solo_is_global_multiple_and_overrides_manual_mutes() {
        let state = ChannelMute::default();
        let a = (&Chip::Ym2608, Instance::Primary, 0);
        let b = (&Chip::Ym2608, Instance::Secondary, 1);
        let c = (&Chip::Ym2151, Instance::Primary, 2);
        assert!(state.set_muted(a.0, a.1, a.2, true));
        assert!(state.set_muted(c.0, c.1, c.2, true));
        assert!(state.set_soloed(a.0, a.1, a.2, true));
        assert!(state.is_muted(a.0, a.1, a.2));
        assert!(!state.is_effectively_muted(a.0, a.1, a.2));
        assert!(state.is_effectively_muted(b.0, b.1, b.2));
        assert!(state.is_effectively_muted(c.0, c.1, c.2));
        assert!(state.set_soloed(b.0, b.1, b.2, true));
        assert!(!state.is_effectively_muted(b.0, b.1, b.2));
        assert!(state.set_soloed(a.0, a.1, a.2, false));
        assert!(state.is_effectively_muted(a.0, a.1, a.2));
        assert!(state.set_soloed(b.0, b.1, b.2, false));
        assert!(state.is_effectively_muted(a.0, a.1, a.2));
        assert!(!state.is_effectively_muted(b.0, b.1, b.2));
        assert!(state.is_effectively_muted(c.0, c.1, c.2));
        assert!(state.set_soloed(&Chip::Ym2203, Instance::Primary, 3, true));
        assert!(state.set_soloed(&Chip::Sn76489, Instance::Primary, 0, true));
    }

    #[test]
    fn solo_obeys_opl_pairs_and_suspends_rhythm_channels() {
        let state = ChannelMute::default();
        let chip = Chip::Ymf262;
        let instance = Instance::Primary;
        state.opl_write(&chip, instance, 1, 0x04, 1);
        assert!(state.set_soloed(&chip, instance, 3, true));
        assert!(state.is_soloed(&chip, instance, 0));
        assert_eq!(state.opl_write(&chip, instance, 0, 0xb0, 0x20), 0x20);
        assert_eq!(state.opl_write(&chip, instance, 0, 0xb1, 0x20), 0);
        assert!(state.set_soloed(&chip, instance, 0, false));
        assert!(!state.is_soloed(&chip, instance, 3));
        assert!(state.set_soloed(&chip, instance, 6, true));
        assert_eq!(state.opl_write(&chip, instance, 0, 0xb0, 0x20), 0);
        state.opl_write(&chip, instance, 0, 0xbd, 0x20);
        assert_eq!(state.opl_write(&chip, instance, 0, 0xb0, 0x20), 0x20);
        assert_eq!(state.opl_write(&chip, instance, 0, 0xb6, 0x20), 0x20);
        assert!(state.is_soloed(&chip, instance, 6));
        state.opl_write(&chip, instance, 0, 0xbd, 0);
        assert_eq!(state.opl_write(&chip, instance, 0, 0xb0, 0x20), 0);
    }

    #[test]
    fn opn_filters_only_selected_fm_key_on_and_instance() {
        let mute = ChannelMute::default();
        assert!(mute.set_muted(&Chip::Ym2608, Instance::Primary, 4, true));
        assert_eq!(
            mute.opn_write(&Chip::Ym2608, Instance::Primary, 0, 0x28, 0xf5),
            0x05
        );
        assert_eq!(
            mute.opn_write(&Chip::Ym2608, Instance::Secondary, 0, 0x28, 0xf5),
            0xf5
        );
        assert_eq!(
            mute.opn_write(&Chip::Ym2608, Instance::Primary, 1, 0x28, 0xf5),
            0xf5
        );
        assert_eq!(
            mute.opn_write(&Chip::Ym2608, Instance::Primary, 0, 0x28, 0xf4),
            0xf4
        );
        assert_eq!(
            mute.opn_write(&Chip::Ym2608, Instance::Primary, 0, 0x08, 0x1f),
            0x1f
        );
        assert_eq!(
            mute.opn_write(&Chip::Ym2612, Instance::Primary, 0, 0x2a, 0x80),
            0x80
        );
        assert!(!mute.set_muted(&Chip::Ym2203, Instance::Primary, 6, true));
        assert!(!mute.set_muted(&Chip::Sn76489, Instance::Primary, 4, true));
    }

    #[test]
    fn ssg_and_ay_masks_clear_only_channel_volume_registers() {
        let mute = ChannelMute::default();
        assert!(mute.set_muted(&Chip::Ym2203, Instance::Primary, 3, true));
        assert_eq!(
            mute.opn_write(&Chip::Ym2203, Instance::Primary, 0, 0x08, 0x1f),
            0
        );
        assert_eq!(
            mute.opn_write(&Chip::Ym2203, Instance::Primary, 0, 0x09, 0x1f),
            0x1f
        );
        assert_eq!(
            mute.opn_write(&Chip::Ym2203, Instance::Primary, 1, 0x08, 0x1f),
            0x1f
        );
        assert_eq!(
            mute.opn_write(&Chip::Ym2203, Instance::Primary, 0, 0x28, 0xf0),
            0xf0
        );

        assert!(mute.set_muted(&Chip::Ym2608, Instance::Primary, 8, true));
        assert_eq!(
            mute.opn_write(&Chip::Ym2608, Instance::Primary, 0, 0x0a, 0x1f),
            0
        );
        assert_eq!(
            mute.opn_write(&Chip::Ym2608, Instance::Primary, 1, 0x0a, 0x1f),
            0x1f
        );

        assert!(mute.set_muted(&Chip::Ay8910, Instance::Primary, 1, true));
        assert_eq!(mute.ay8910_write(Instance::Primary, 0x09, 0x1f), 0);
        assert_eq!(mute.ay8910_write(Instance::Primary, 0x08, 0x1f), 0x1f);
        assert_eq!(mute.ay8910_write(Instance::Secondary, 0x09, 0x1f), 0x1f);
    }

    #[test]
    fn sn76489_mask_tracks_latch_and_mutes_volume_bytes_only() {
        let mute = ChannelMute::default();
        assert!(mute.set_muted(&Chip::Sn76489, Instance::Primary, 0, true));
        assert_eq!(mute.sn76489_write(Instance::Primary, 0x83), 0x83);
        assert_eq!(mute.sn76489_write(Instance::Primary, 0x02), 0x02);
        assert_eq!(mute.sn76489_write(Instance::Primary, 0x93), 0x9f);
        assert_eq!(mute.sn76489_write(Instance::Primary, 0x04), 0x0f);
        assert_eq!(mute.sn76489_write(Instance::Primary, 0xb3), 0xb3);
        assert_eq!(mute.sn76489_write(Instance::Primary, 0x03), 0x03);
        assert_eq!(mute.sn76489_write(Instance::Secondary, 0x93), 0x93);
        assert_eq!(mute.sn76489_write(Instance::Secondary, 0x04), 0x04);

        assert!(mute.set_muted(&Chip::Sn76489, Instance::Primary, 0, false));
        assert_eq!(mute.sn76489_write(Instance::Primary, 0x97), 0x97);
        assert_eq!(mute.sn76489_write(Instance::Primary, 0x05), 0x05);
    }

    #[test]
    fn opl_pairs_share_mute_only_while_enabled() {
        let mute = ChannelMute::default();
        let chip = Chip::Ymf262;
        let instance = Instance::Primary;
        assert!(mute.set_muted(&chip, instance, 3, true));
        assert_eq!(mute.opl_write(&chip, instance, 0, 0xb0, 0x3f), 0x3f);
        assert_eq!(mute.opl_write(&chip, instance, 1, 0x04, 1), 1);
        assert_eq!(mute.paired_channel(&chip, instance, 0), Some(3));
        assert_eq!(mute.opl_write(&chip, instance, 0, 0xb0, 0x3f), 0x1f);
        assert!(mute.set_muted(&chip, instance, 0, false));
        assert!(!mute.is_muted(&chip, instance, 3));
        assert_eq!(mute.opl_write(&chip, instance, 0, 0xb0, 0x3f), 0x3f);
    }

    #[test]
    fn rhythm_mode_never_filters_percussion_channels() {
        let mute = ChannelMute::default();
        let instance = Instance::Primary;
        assert!(mute.set_muted(&Chip::Ym2413, instance, 6, true));
        assert_eq!(mute.opll_write(instance, 0x26, 0x1f), 0x0f);
        assert_eq!(mute.opll_write(instance, 0x0e, 0x3f), 0x3f);
        assert!(mute.rhythm_channel(&Chip::Ym2413, instance, 6));
        assert_eq!(mute.opll_write(instance, 0x26, 0x1f), 0x1f);
        mute.opll_write(instance, 0x0e, 0);
        assert_eq!(mute.opll_write(instance, 0x26, 0x1f), 0x0f);

        assert!(mute.set_muted(&Chip::Ym3812, instance, 8, true));
        assert_eq!(mute.opl_write(&Chip::Ym3812, instance, 0, 0xb8, 0x3f), 0x1f);
        assert_eq!(mute.opl_write(&Chip::Ym3812, instance, 0, 0xbd, 0x3f), 0x3f);
        assert_eq!(mute.opl_write(&Chip::Ym3812, instance, 0, 0xb8, 0x3f), 0x3f);
    }

    #[test]
    fn every_opl_pair_is_scoped_to_its_chip_and_instance() {
        let mute = ChannelMute::default();
        for chip in [Chip::Ymf262, Chip::Ymf278b] {
            for instance in [Instance::Primary, Instance::Secondary] {
                for bit in 0..6 {
                    mute.opl_write(&chip, instance, 1, 0x04, 1 << bit);
                    let first = bit / 3 * 9 + bit % 3;
                    let second = first + 3;
                    assert_eq!(mute.paired_channel(&chip, instance, first), Some(second));
                    assert!(mute.set_muted(&chip, instance, second, true));
                    assert!(mute.is_muted(&chip, instance, first));
                    assert_eq!(
                        mute.opl_write(&chip, instance, first / 9, 0xb0 + first % 9, 0x3f),
                        0x1f
                    );
                    assert!(mute.set_muted(&chip, instance, first, false));
                    assert!(!mute.is_muted(&chip, instance, second));
                }
                mute.opl_write(&chip, instance, 1, 0x04, 0);
            }
        }
    }
}
