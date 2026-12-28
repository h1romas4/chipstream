#![no_main]

use libfuzzer_sys::fuzz_target;
use soundlog::xgm::{XgmDocument, XgmParseLimits};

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
    let _ = XgmDocument::parse_with_limits(data, limits);
});
