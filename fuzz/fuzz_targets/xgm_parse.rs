#![no_main]

use libfuzzer_sys::fuzz_target;
use soundlog::VgmStream;
use soundlog::xgm::{XgmDocument, XgmParseLimits, XgmPlaybackOptions, XgmVgmGenerator};

fuzz_target!(|data: &[u8]| {
    if data.len() > 65_536 {
        return;
    }
    let limits = XgmParseLimits {
        max_sample_data_bytes: Some(65_536),
        max_sample_bytes: Some(65_536),
        max_tracks: Some(64),
        max_commands: Some(4_096),
        ..Default::default()
    };
    if let Ok(document) = XgmDocument::parse_with_limits(data, limits) {
        let header = document.header.timing.vgm_header();
        let options = XgmPlaybackOptions {
            work_limits: Some(chipstream_fuzz::WORK_LIMITS),
            ..Default::default()
        };
        if let Ok(generator) = XgmVgmGenerator::new(document, options) {
            chipstream_fuzz::consume_stream(
                VgmStream::from_generator(Box::new(generator)),
                &header,
            );
        }
    }
});
