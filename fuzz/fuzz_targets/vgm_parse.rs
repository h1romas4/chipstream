#![no_main]

use libfuzzer_sys::fuzz_target;
use soundlog::{VgmDocument, VgmParseLimits};

fuzz_target!(|data: &[u8]| {
    if data.len() > 65_536 {
        return;
    }
    let limits = VgmParseLimits {
        max_commands: Some(4_096),
        ..Default::default()
    };
    let _ = VgmDocument::parse_with_limits(data, limits);
});
