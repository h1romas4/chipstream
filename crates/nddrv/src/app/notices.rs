use std::io::Read;
use std::sync::OnceLock;

const EMBEDDED_NOTICES: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/third-party-notices.md.gz"));
const DISPLAY_LINE_WIDTH: usize = 80;

pub(super) struct Notices {
    pub text: String,
    pub lines: Vec<String>,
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
    let lines = text.lines().flat_map(display_lines).collect();
    Ok(Notices { text, lines })
}

fn display_lines(line: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut start = 0;
    for (count, (index, _)) in line.char_indices().enumerate() {
        if count > 0 && count % DISPLAY_LINE_WIDTH == 0 {
            result.push(line[start..index].to_string());
            start = index;
        }
    }
    result.push(line[start..].to_string());
    result
}

#[cfg(test)]
mod tests {
    use super::{DISPLAY_LINE_WIDTH, EMBEDDED_NOTICES, decode, display_lines};

    #[test]
    fn embedded_notices_match_source() {
        let notices = decode(EMBEDDED_NOTICES).unwrap();
        assert_eq!(notices.text, include_str!("../../THIRD_PARTY_NOTICES.md"));
    }

    #[test]
    fn display_lines_preserve_unicode_and_empty_lines() {
        let text = format!("{}終", "a".repeat(DISPLAY_LINE_WIDTH));
        assert_eq!(display_lines(&text).concat(), text);
        assert_eq!(display_lines("").as_slice(), [""]);
        assert!(
            display_lines(&text)
                .iter()
                .all(|line| line.chars().count() <= DISPLAY_LINE_WIDTH)
        );
    }

    #[test]
    fn display_lines_keep_typical_license_lines_together() {
        let line = "a".repeat(80);
        assert_eq!(display_lines(&line), vec![line.clone()]);
        assert_eq!(display_lines(&format!("{line}b")), vec![line, "b".into()]);
    }

    #[test]
    fn invalid_compressed_notices_return_an_error() {
        assert!(decode(b"invalid").is_err());
    }
}
