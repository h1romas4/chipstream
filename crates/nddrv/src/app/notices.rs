use std::io::Read;
use std::sync::OnceLock;

use gpui_kit::SharedString;

const EMBEDDED_NOTICES: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/third-party-notices.md.gz"));

pub(super) struct Notices {
    pub text: SharedString,
}

pub(super) fn load() -> Result<&'static Notices, &'static str> {
    static NOTICES: OnceLock<Result<Notices, String>> = OnceLock::new();
    NOTICES
        .get_or_init(|| decode(EMBEDDED_NOTICES).map_err(|error| error.to_string()))
        .as_ref()
        .map_err(String::as_str)
}

fn decode(compressed: &[u8]) -> std::io::Result<Notices> {
    let mut text = String::new();
    flate2::read::GzDecoder::new(compressed).read_to_string(&mut text)?;
    Ok(Notices { text: text.into() })
}

#[cfg(test)]
mod tests {
    use super::{EMBEDDED_NOTICES, decode};

    #[test]
    fn embedded_notices_match_source() {
        let notices = decode(EMBEDDED_NOTICES).unwrap();
        assert_eq!(
            notices.text.as_ref(),
            include_str!("../../THIRD_PARTY_NOTICES.md")
        );
    }

    #[test]
    fn invalid_compressed_notices_return_an_error() {
        assert!(decode(b"invalid").is_err());
    }
}
