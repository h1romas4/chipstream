#![no_main]

use libfuzzer_sys::fuzz_target;
use soundlog::mdx::document::{MdxDocument, MdxParseLimits};
use soundlog::mdx::package::MdxPackage;

fuzz_target!(|data: &[u8]| {
    if data.len() > 65_536 {
        return;
    }
    let limits = MdxParseLimits {
        max_commands: Some(4_096),
    };
    if let Ok(mdx) = MdxDocument::parse_with_limits(data, limits) {
        chipstream_fuzz::consume_mdx(MdxPackage { mdx, pdx: None });
    }
});
