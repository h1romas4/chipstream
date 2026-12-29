use chipstream::sequencer::{VgmRenderLimits, VgmSequencer, VgmSequencerError};

const CHUNK_FRAMES: usize = 512;
const MAX_BLOCKS: usize = 8;

pub fn render(data: &[u8]) -> Result<usize, VgmSequencerError> {
    let mut sequencer = VgmSequencer::from_vgm(data, 44_100, CHUNK_FRAMES, Default::default())?;
    sequencer.set_stream_work_limits(Some(super::WORK_LIMITS))?;
    sequencer.set_render_limits(VgmRenderLimits {
        max_queued_frames_per_voice: 16_384,
        max_total_queued_frames: 65_536,
        max_native_samples_per_capture: 65_536,
        max_native_samples_per_render: 262_144,
        max_fixed_rate_clock_ticks_per_render: 262_144,
    })?;

    let mut frames = 0;
    for _ in 0..MAX_BLOCKS {
        match sequencer.render()? {
            Some(block) => frames += block.frames().len(),
            None => break,
        }
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use soundlog::VgmBuilder;
    use soundlog::chip::Chip;
    use soundlog::vgm::command::{Instance, WaitSamples};

    use super::*;

    #[test]
    fn renders_a_seed_and_rejects_invalid_vgm() {
        let seed = include_bytes!("../../crates/soundlog/assets/vgm/ym2151_a4.vgm");
        assert!(render(seed).unwrap() > 0);
        assert!(render(b"not a VGM").is_err());
    }

    #[test]
    fn limits_rendered_frames_for_long_input() {
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
        builder.add_vgm_command(WaitSamples(32_768));
        let bytes: Vec<u8> = builder.finalize().try_into().unwrap();
        assert_eq!(render(&bytes).unwrap(), CHUNK_FRAMES * MAX_BLOCKS);
    }
}
