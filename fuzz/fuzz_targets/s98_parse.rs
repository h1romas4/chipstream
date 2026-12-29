#![no_main]

use libfuzzer_sys::fuzz_target;
use soundlog::VgmStream;
use soundlog::s98::{S98Document, S98ParseLimits, S98PlaybackOptions, S98VgmGenerator};

fuzz_target!(|data: &[u8]| {
    if data.len() > 65_536 {
        return;
    }
    let limits = S98ParseLimits {
        max_commands: Some(4_096),
        max_tag_bytes: Some(16_384),
    };
    if let Ok(document) = S98Document::parse_with_limits(data, limits) {
        let options = S98PlaybackOptions {
            work_limits: Some(chipstream_fuzz::WORK_LIMITS),
            ..Default::default()
        };
        if let Ok(generator) = S98VgmGenerator::new(document, options) {
            let header = generator.vgm_header().clone();
            chipstream_fuzz::consume_stream(
                VgmStream::from_generator(Box::new(generator)),
                &header,
            );
        }
    }
});
