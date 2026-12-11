//! Chip-specific channel-mute tracking and register transformations.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

use super::{Chip, Instance};
use crate::chip::ChipRegisterWrite;

/// Chips for which the channel-mute mapping is defined.
pub const SUPPORTED_CHIPS: [Chip; 22] = [
    Chip::Ym2151,
    Chip::Ym2203,
    Chip::Ym2413,
    Chip::Ym2608,
    Chip::Ym2610b,
    Chip::Ym2612,
    Chip::Ym3526,
    Chip::Y8950,
    Chip::Ym3812,
    Chip::Ymf262,
    Chip::Ymf278b,
    Chip::Sn76489,
    Chip::Ay8910,
    Chip::K051649,
    Chip::Saa1099,
    Chip::WonderSwan,
    Chip::Vsu,
    Chip::Ymf271,
    Chip::Huc6280,
    Chip::Pokey,
    Chip::GbDmg,
    Chip::NesApu,
];

/// Index of a supported chip in [`SUPPORTED_CHIPS`].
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

/// Number of FM channels or physical slots.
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

/// Number of FM and SSG channels.
pub fn tracked_channels(chip: &Chip) -> Option<u8> {
    fm_channels(chip).map(|count| match chip {
        Chip::Ym2203 | Chip::Ym2608 | Chip::Ym2610b => count + 3,
        _ => count,
    })
}

/// Number of channels represented by the mute mapping.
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

fn instance_index(instance: Instance) -> usize {
    match instance {
        Instance::Primary => 0,
        Instance::Secondary => 1,
    }
}

#[derive(Default)]
struct Source {
    opl_pairs: AtomicU8,
    rhythm: AtomicBool,
    sn_latch: AtomicU8,
    ymf271_sync: AtomicU32,
}

#[derive(Clone, Copy)]
struct SourceSnapshot {
    opl_pairs: u8,
    rhythm: bool,
    sn_latch: u8,
    ymf271_sync: u32,
}

/// Register history used by [`ChannelMuteTracker`], excluding selections.
pub struct ChannelMuteSnapshot([[SourceSnapshot; 2]; 22]);

/// Chip-specific mute tracking, independent of mute and solo selection policy.
#[derive(Default)]
pub struct ChannelMuteTracker {
    sources: [[Source; 2]; 22],
}

/// Supplies the effective mute selection and its chip-specific tracker.
pub trait ChannelMutePolicy: Send + Sync {
    /// Register history shared with the caller.
    fn tracker(&self) -> &ChannelMuteTracker;

    /// Whether a channel is currently muted.
    fn is_channel_muted(&self, chip: &Chip, instance: Instance, channel: u8) -> bool;
}

impl ChannelMuteTracker {
    fn source(&self, chip: &Chip, instance: Instance) -> Option<&Source> {
        Some(&self.sources[chip_index(chip)?][instance_index(instance)])
    }

    /// Capture tracking state without capturing mute selections.
    pub fn snapshot(&self) -> ChannelMuteSnapshot {
        ChannelMuteSnapshot(std::array::from_fn(|chip| {
            std::array::from_fn(|instance| {
                let source = &self.sources[chip][instance];
                SourceSnapshot {
                    opl_pairs: source.opl_pairs.load(Ordering::Acquire),
                    rhythm: source.rhythm.load(Ordering::Acquire),
                    sn_latch: source.sn_latch.load(Ordering::Acquire),
                    ymf271_sync: source.ymf271_sync.load(Ordering::Acquire),
                }
            })
        }))
    }

    /// Restore tracking state without changing mute selections.
    pub fn restore(&self, snapshot: &ChannelMuteSnapshot) {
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

    /// Reset tracking state without changing mute selections.
    pub fn reset(&self) {
        for source in self.sources.iter().flatten() {
            source.opl_pairs.store(0, Ordering::Release);
            source.rhythm.store(false, Ordering::Release);
            source.sn_latch.store(0, Ordering::Release);
            source.ymf271_sync.store(0, Ordering::Release);
        }
    }

    /// Return the mask of channels grouped with the given channel.
    pub fn channel_group(&self, chip: &Chip, instance: Instance, channel: u8) -> Option<u64> {
        if mask_channels(chip).is_none_or(|count| channel >= count) {
            return None;
        }
        let source = self.source(chip, instance)?;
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
        Some(mask)
    }

    /// Whether a supported source is currently in rhythm mode.
    pub fn rhythm_mode(&self, chip: &Chip, instance: Instance) -> bool {
        self.source(chip, instance)
            .is_some_and(|source| source.rhythm.load(Ordering::Acquire))
    }

    /// Whether a channel belongs to an active OPL rhythm group.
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
            && self.rhythm_mode(chip, instance)
    }

    /// Apply muting to a write after any user-provided write filter.
    pub fn filter_write(
        &self,
        instance: Instance,
        mut write: ChipRegisterWrite,
        muted: impl Fn(&Chip, Instance, u8) -> bool,
    ) -> ChipRegisterWrite {
        match &mut write {
            ChipRegisterWrite::Ym2151(spec) if spec.register == 0x08 => {
                if muted(&Chip::Ym2151, instance, spec.value & 7) {
                    spec.value &= 7;
                }
            }
            ChipRegisterWrite::Ym2203(spec) => {
                spec.value = self.opn(
                    &Chip::Ym2203,
                    instance,
                    0,
                    spec.register,
                    spec.value,
                    &muted,
                )
            }
            ChipRegisterWrite::Ym2608(spec) => {
                spec.value = self.opn(
                    &Chip::Ym2608,
                    instance,
                    spec.port,
                    spec.register,
                    spec.value,
                    &muted,
                )
            }
            ChipRegisterWrite::Ym2610(spec) => {
                spec.value = self.opn(
                    &Chip::Ym2610b,
                    instance,
                    spec.port,
                    spec.register,
                    spec.value,
                    &muted,
                )
            }
            ChipRegisterWrite::Ym2612(spec) => {
                spec.value = self.opn(
                    &Chip::Ym2612,
                    instance,
                    spec.port,
                    spec.register,
                    spec.value,
                    &muted,
                )
            }
            ChipRegisterWrite::Ym2413(spec) => {
                let chip = Chip::Ym2413;
                if spec.register == 0x0e {
                    self.source(&chip, instance)
                        .expect("known chip")
                        .rhythm
                        .store(spec.value & 0x20 != 0, Ordering::Release);
                }
                if (0x20..=0x28).contains(&spec.register) {
                    let channel = spec.register - 0x20;
                    if !self.rhythm_channel(&chip, instance, channel)
                        && muted(&chip, instance, channel)
                    {
                        spec.value &= !0x10;
                    }
                }
            }
            ChipRegisterWrite::Ym3526(spec) => {
                spec.value = self.opl(
                    &Chip::Ym3526,
                    instance,
                    0,
                    spec.register,
                    spec.value,
                    &muted,
                )
            }
            ChipRegisterWrite::Y8950(spec) => {
                spec.value = self.opl(&Chip::Y8950, instance, 0, spec.register, spec.value, &muted)
            }
            ChipRegisterWrite::Ym3812(spec) => {
                spec.value = self.opl(
                    &Chip::Ym3812,
                    instance,
                    0,
                    spec.register,
                    spec.value,
                    &muted,
                )
            }
            ChipRegisterWrite::Ymf262(spec) => {
                spec.value = self.opl(
                    &Chip::Ymf262,
                    instance,
                    spec.port,
                    spec.register,
                    spec.value,
                    &muted,
                )
            }
            ChipRegisterWrite::Ymf278b(spec) => {
                spec.value = self.opl(
                    &Chip::Ymf278b,
                    instance,
                    spec.port,
                    spec.register,
                    spec.value,
                    &muted,
                )
            }
            ChipRegisterWrite::Ymf271(spec) if spec.register < 0x10 && spec.register & 3 != 3 => {
                let group = (spec.register / 4) * 3 + spec.register % 4;
                if spec.port == 6 {
                    let source = self.source(&Chip::Ymf271, instance).expect("known chip");
                    let shift = group * 2;
                    let bits = u32::from(spec.value & 3) << shift;
                    source
                        .ymf271_sync
                        .try_update(Ordering::AcqRel, Ordering::Acquire, |sync| {
                            Some((sync & !(3 << shift)) | bits)
                        })
                        .expect("sync update always succeeds");
                } else if spec.port < 4 && muted(&Chip::Ymf271, instance, group + spec.port * 12) {
                    spec.value &= !1;
                }
            }
            ChipRegisterWrite::Ay8910(spec)
                if (0x08..=0x0a).contains(&spec.register)
                    && muted(&Chip::Ay8910, instance, spec.register - 0x08) =>
            {
                spec.value &= !0x1f
            }
            ChipRegisterWrite::Scc1(spec)
                if spec.port == 2
                    && spec.register < 5
                    && muted(&Chip::K051649, instance, spec.register) =>
            {
                spec.value &= !0x0f
            }
            ChipRegisterWrite::Saa1099(spec)
                if spec.register & 0x1f < 6
                    && muted(&Chip::Saa1099, instance, spec.register & 0x1f) =>
            {
                spec.value = 0
            }
            ChipRegisterWrite::WonderSwanReg(spec)
                if (0x08..=0x0b).contains(&spec.register)
                    && muted(&Chip::WonderSwan, instance, spec.register - 0x08) =>
            {
                spec.value = 0
            }
            ChipRegisterWrite::Psg(spec) => {
                let source = self.source(&Chip::Sn76489, instance).expect("known chip");
                if spec.value & 0x80 != 0 {
                    let channel = (spec.value >> 5) & 3;
                    let volume = spec.value & 0x10 != 0;
                    source
                        .sn_latch
                        .store(channel | (u8::from(volume) << 2) | 0x08, Ordering::Release);
                    if volume && muted(&Chip::Sn76489, instance, channel) {
                        spec.value |= 0x0f;
                    }
                } else {
                    let latch = source.sn_latch.load(Ordering::Acquire);
                    if latch & 0x0c == 0x0c && muted(&Chip::Sn76489, instance, latch & 3) {
                        spec.value |= 0x0f;
                    }
                }
            }
            _ => {}
        }
        write
    }

    fn opn(
        &self,
        chip: &Chip,
        instance: Instance,
        port: u8,
        register: u8,
        mut value: u8,
        muted: &impl Fn(&Chip, Instance, u8) -> bool,
    ) -> u8 {
        let offset = match chip {
            Chip::Ym2203 => Some(3),
            Chip::Ym2608 | Chip::Ym2610b => Some(6),
            _ => None,
        };
        if port == 0
            && (0x08..=0x0a).contains(&register)
            && let Some(offset) = offset
            && muted(chip, instance, offset + register - 0x08)
        {
            value &= !0x1f;
        }
        if port == 0 && register == 0x28 {
            let local = value & 3;
            let channel = local + if value & 4 != 0 { 3 } else { 0 };
            if local < 3 && muted(chip, instance, channel) {
                value &= 0x0f;
            }
        }
        value
    }

    fn opl(
        &self,
        chip: &Chip,
        instance: Instance,
        port: u8,
        register: u8,
        mut value: u8,
        muted: &impl Fn(&Chip, Instance, u8) -> bool,
    ) -> u8 {
        if let Some(source) = self.source(chip, instance) {
            if port == 0 && register == 0xbd {
                source.rhythm.store(value & 0x20 != 0, Ordering::Release);
            }
            if port == 1 && register == 0x04 {
                source.opl_pairs.store(value & 0x3f, Ordering::Release);
            }
        }
        if port <= 1 && (0xb0..=0xb8).contains(&register) {
            let channel = port * 9 + register - 0xb0;
            if !self.rhythm_channel(chip, instance, channel) && muted(chip, instance, channel) {
                value &= !0x20;
            }
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soundlog::chip::{PsgSpec, Ymf262Spec, Ymf271Spec};

    #[test]
    fn snapshot_restores_chip_history_for_each_instance() {
        let tracker = ChannelMuteTracker::default();
        let primary = Instance::Primary;
        let secondary = Instance::Secondary;
        let no_mute = |_: &Chip, _: Instance, _: u8| false;
        tracker.filter_write(
            primary,
            ChipRegisterWrite::Ymf262(Ymf262Spec {
                port: 1,
                register: 4,
                value: 1,
            }),
            no_mute,
        );
        tracker.filter_write(
            secondary,
            ChipRegisterWrite::Ymf271(Ymf271Spec {
                port: 6,
                register: 0,
                value: 3,
            }),
            no_mute,
        );
        tracker.filter_write(
            primary,
            ChipRegisterWrite::Psg(PsgSpec { value: 0x90 }),
            no_mute,
        );
        let snapshot = tracker.snapshot();
        tracker.reset();
        assert_eq!(tracker.channel_group(&Chip::Ymf262, primary, 0), Some(1));
        tracker.restore(&snapshot);
        assert_eq!(tracker.channel_group(&Chip::Ymf262, primary, 0), Some(9));
        assert_eq!(tracker.channel_group(&Chip::Ymf262, secondary, 0), Some(1));
        assert_eq!(tracker.channel_group(&Chip::Ymf271, secondary, 0), Some(1));
        let mute = |chip: &Chip, instance: Instance, channel: u8| {
            *chip == Chip::Sn76489 && instance == primary && channel == 0
        };
        assert_eq!(
            tracker.filter_write(primary, ChipRegisterWrite::Psg(PsgSpec { value: 4 }), mute),
            ChipRegisterWrite::Psg(PsgSpec { value: 15 })
        );
        assert_eq!(
            tracker.filter_write(
                secondary,
                ChipRegisterWrite::Psg(PsgSpec { value: 4 }),
                mute
            ),
            ChipRegisterWrite::Psg(PsgSpec { value: 4 })
        );
    }

    #[test]
    fn chip_indices_match_the_supported_chip_list() {
        for (index, chip) in SUPPORTED_CHIPS.iter().enumerate() {
            assert_eq!(chip_index(chip), Some(index));
        }
    }
}
