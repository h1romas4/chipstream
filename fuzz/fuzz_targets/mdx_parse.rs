#![no_main]

use libfuzzer_sys::fuzz_target;
use soundlog::mdx::document::{MdxDocument, MdxParseLimits};

fuzz_target!(|data: &[u8]| {
    if data.len() > 65_536 {
        return;
    }
    let limits = MdxParseLimits {
        max_commands: Some(4_096),
    };
    let _ = MdxDocument::parse_with_limits(data, limits);
});
