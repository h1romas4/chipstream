#![no_main]

use libfuzzer_sys::fuzz_target;
use soundlog::s98::{S98Document, S98ParseLimits};

fuzz_target!(|data: &[u8]| {
    if data.len() > 65_536 {
        return;
    }
    let limits = S98ParseLimits {
        max_commands: Some(4_096),
        max_tag_bytes: Some(16_384),
    };
    let _ = S98Document::parse_with_limits(data, limits);
});
