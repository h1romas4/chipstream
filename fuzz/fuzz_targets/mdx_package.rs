#![no_main]

use libfuzzer_sys::fuzz_target;
use soundlog::mdx::document::MdxParseLimits;
use soundlog::mdx::package::MdxPackage;

fuzz_target!(|data: &[u8]| {
    if data.len() < 4 || data.len() > 65_536 {
        return;
    }
    let length = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let payload = &data[4..];
    let (mdx, pdx) = payload.split_at(length % (payload.len() + 1));
    let limits = MdxParseLimits {
        max_commands: Some(4_096),
    };
    if let Ok(package) = MdxPackage::parse_with_limits(mdx, Some(pdx), limits) {
        for reference in package.pcm_references() {
            let _ = package.pcm_sample_bytes(&reference);
        }
        chipstream_fuzz::consume_mdx(package);
    }
});
