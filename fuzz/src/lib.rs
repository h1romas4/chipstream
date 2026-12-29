use std::time::Duration;

use soundlog::mdx::convert::{MdxToVgmOptions, to_vgm_stream_generator};
use soundlog::mdx::package::MdxPackage;
use soundlog::stream_budget::StreamWorkLimits;
use soundlog::{VgmCallbackStream, VgmHeader, VgmStream, VgmStreamResult};

pub mod chipstream_vgm;

pub const WORK_LIMITS: StreamWorkLimits = StreamWorkLimits {
    max_burst: 4_096,
    work_per_second: 4_096,
};

pub fn consume_stream(mut stream: VgmStream, header: &VgmHeader) {
    stream.set_loop_count(Some(1));
    stream.set_work_limits(Some(WORK_LIMITS));
    stream.set_max_data_block_size(4 * 1024 * 1024);
    let mut stream = VgmCallbackStream::new(stream);
    stream.track_chips(&header.chip_instances());
    for result in stream.take(4_096) {
        if !matches!(result, Ok(VgmStreamResult::Command(_))) {
            break;
        }
    }
}

pub fn consume_mdx(package: MdxPackage) {
    let options = MdxToVgmOptions {
        loop_count: Some(1),
        max_duration: Some(Duration::from_secs(10)),
        max_steps: Some(4_096),
        work_limits: Some(WORK_LIMITS),
        max_decoded_pcm_samples: Some(65_536),
        ..Default::default()
    };
    let header = VgmHeader {
        ym2151_clock: options.ym2151_clock,
        okim6258_clock: if package.pdx.is_some() {
            options.okim6258_clock
        } else {
            0
        },
        ..Default::default()
    };
    if let Ok(generator) = to_vgm_stream_generator(package, options) {
        consume_stream(VgmStream::from_generator(generator), &header);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use soundlog::vgm::command::{VgmCommand, WaitSamples};
    use soundlog::{ParseError, VgmCommandGenerator};

    use super::*;

    #[derive(Debug)]
    struct Generator {
        calls: Rc<Cell<usize>>,
        fail_at: Option<usize>,
    }

    impl VgmCommandGenerator for Generator {
        fn next_command(&mut self) -> Result<Option<VgmCommand>, ParseError> {
            let calls = self.calls.get() + 1;
            self.calls.set(calls);
            if self.fail_at == Some(calls) {
                return Err(ParseError::DataInconsistency("test error".into()));
            }
            Ok(Some(VgmCommand::WaitSamples(WaitSamples(1))))
        }
    }

    #[test]
    fn stream_stops_after_an_error() {
        let calls = Rc::new(Cell::new(0));
        let generator = Generator {
            calls: Rc::clone(&calls),
            fail_at: Some(3),
        };
        consume_stream(
            VgmStream::from_generator(Box::new(generator)),
            &VgmHeader::default(),
        );
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn stream_iteration_is_bounded() {
        let calls = Rc::new(Cell::new(0));
        let generator = Generator {
            calls: Rc::clone(&calls),
            fail_at: None,
        };
        consume_stream(
            VgmStream::from_generator(Box::new(generator)),
            &VgmHeader::default(),
        );
        assert_eq!(calls.get(), 4_096);
    }
}
