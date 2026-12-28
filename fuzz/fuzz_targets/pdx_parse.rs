#![no_main]

use libfuzzer_sys::fuzz_target;
use soundlog::mdx::pdx::PdxDocument;

fuzz_target!(|data: &[u8]| {
    if data.len() > 65_536 {
        return;
    }
    let _ = PdxDocument::parse(data);
});
