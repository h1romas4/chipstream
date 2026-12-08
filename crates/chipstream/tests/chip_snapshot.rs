use chipstream::chip::{ChipError, SoundChip, YmfmChip};
use soundlog::chip::{Chip, Y8950Spec};
use ymfm_sys::{InterfaceHandler, ffi::AccessClass};

#[cfg(feature = "okim6258")]
use chipstream::chip::Okim6258;
#[cfg(feature = "okim6295")]
use chipstream::chip::Okim6295;
#[cfg(feature = "pwm")]
use chipstream::chip::Pwm;
#[cfg(feature = "segapcm")]
use chipstream::chip::SegaPcm;
#[cfg(feature = "sn76496")]
use chipstream::chip::Sn76496;
#[cfg(feature = "c140")]
use chipstream::chip::{C140, C140Type};

fn assert_restore_replays_identically(chip: &mut dyn SoundChip) {
    let mut warmup = vec![0; chip.channels() * 37];
    chip.generate(&mut warmup).unwrap();

    let snapshot = chip.save_state().unwrap();
    let mut expected = vec![0; chip.channels() * 53];
    chip.generate(&mut expected).unwrap();

    chip.restore_state(snapshot.as_ref()).unwrap();
    let mut actual = vec![0; chip.channels() * 53];
    chip.generate(&mut actual).unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn ymfm_state_can_be_restored() {
    let mut chip = YmfmChip::new(Chip::Ym2151, 4_000_000).unwrap();
    assert_restore_replays_identically(&mut chip);
}

#[test]
fn y8950_restores_active_adpcm_playback() {
    let handler = InterfaceHandler {
        ymfm_external_read: Some(Box::new(|access, address| {
            assert!(matches!(access, AccessClass::AdpcmB));
            ((address.wrapping_mul(37) + 0x71) & 0xff) as u8
        })),
        ..Default::default()
    };
    let mut chip = YmfmChip::with_handler(Chip::Y8950, 3_579_545, handler).unwrap();
    for (register, value) in [
        (0x08, 0x01),
        (0x09, 0x00),
        (0x0a, 0x00),
        (0x0b, 0xff),
        (0x0c, 0xff),
        (0x10, 0xff),
        (0x11, 0xff),
        (0x12, 0xff),
        (0x07, 0xa0),
    ] {
        chip.write(Y8950Spec { register, value }).unwrap();
    }
    let mut warmup = vec![0; chip.channels() * 3_000];
    chip.generate(&mut warmup).unwrap();
    let snapshot = chip.save_state().unwrap();
    let mut expected = vec![0; chip.channels() * 4_000];
    chip.generate(&mut expected).unwrap();
    assert!(expected.iter().any(|sample| *sample != 0));
    chip.restore_state(snapshot.as_ref()).unwrap();
    let mut actual = vec![0; expected.len()];
    chip.generate(&mut actual).unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn ymfm_variant_snapshots_cannot_be_restored_into_a_different_variant() {
    for (mut original, mut other) in [
        (
            YmfmChip::with_ym2413_variant(3_579_545, false, Default::default()).unwrap(),
            YmfmChip::with_ym2413_variant(3_579_545, true, Default::default()).unwrap(),
        ),
        (
            YmfmChip::with_ym2612_variant(7_670_454, false, Default::default()).unwrap(),
            YmfmChip::with_ym2612_variant(7_670_454, true, Default::default()).unwrap(),
        ),
        (
            YmfmChip::with_ym2151_variant(4_000_000, false, Default::default()).unwrap(),
            YmfmChip::with_ym2151_variant(4_000_000, true, Default::default()).unwrap(),
        ),
        (
            YmfmChip::with_ym2610_variant(8_000_000, false, Default::default()).unwrap(),
            YmfmChip::with_ym2610_variant(8_000_000, true, Default::default()).unwrap(),
        ),
    ] {
        assert_restore_replays_identically(&mut other);
        let state = original.save_state().unwrap();
        assert!(matches!(
            other.restore_state(state.as_ref()),
            Err(ChipError::InvalidStateSnapshot(_))
        ));
    }
}

#[cfg(feature = "c140")]
#[test]
fn c140_state_can_be_restored() {
    let mut chip = C140::new(12_288_000, C140Type::System2).unwrap();
    assert_restore_replays_identically(&mut chip);
}

#[cfg(feature = "sn76496")]
#[test]
fn sn76496_state_can_be_restored() {
    let mut chip = Sn76496::new(3_579_545).unwrap();
    assert_restore_replays_identically(&mut chip);
}

#[cfg(feature = "segapcm")]
#[test]
fn sega_pcm_state_can_be_restored() {
    let mut chip = SegaPcm::new(4_000_000).unwrap();
    assert_restore_replays_identically(&mut chip);
}

#[cfg(feature = "okim6258")]
#[test]
fn okim6258_state_can_be_restored() {
    let mut chip = Okim6258::new(8_000_000).unwrap();
    assert_restore_replays_identically(&mut chip);
}

#[cfg(feature = "okim6295")]
#[test]
fn okim6295_state_can_be_restored() {
    let mut chip = Okim6295::new(1_000_000).unwrap();
    assert_restore_replays_identically(&mut chip);
}

#[cfg(feature = "pwm")]
#[test]
fn pwm_state_can_be_restored() {
    let mut chip = Pwm::new(44_100).unwrap();
    assert_restore_replays_identically(&mut chip);
}
