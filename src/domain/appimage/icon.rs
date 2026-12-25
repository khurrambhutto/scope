//! Validation for icons taken from an AppImage before Scope shows them or
//! writes them to `~/AppImages/.icons`.

pub const MAX_PNG_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_SVG_BYTES: u64 = 1024 * 1024;
const MAX_PNG_SIDE: u32 = 2048;

/// Returns the icon's extension when the bytes are a PNG with a valid header
/// no larger than 2048×2048, or a self-contained SVG of at most 1 MiB.
pub fn validate(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return valid_png(bytes).then_some("png");
    }
    valid_svg(bytes).then_some("svg")
}

fn valid_png(bytes: &[u8]) -> bool {
    if bytes.len() as u64 > MAX_PNG_BYTES || bytes.len() < 24 {
        return false;
    }
    let be = |range: std::ops::Range<usize>| {
        u32::from_be_bytes(bytes[range].try_into().unwrap_or_default())
    };
    let side = |value: u32| (1..=MAX_PNG_SIDE).contains(&value);
    be(8..12) == 13 && &bytes[12..16] == b"IHDR" && side(be(16..20)) && side(be(20..24))
}

fn valid_svg(bytes: &[u8]) -> bool {
    if bytes.len() as u64 > MAX_SVG_BYTES {
        return false;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let head = text.trim_start_matches('\u{feff}').trim_start();
    let lower = text.to_ascii_lowercase();
    head.starts_with('<')
        && lower.contains("<svg")
        && !["<!entity", "<script", "@import"]
            .iter()
            .any(|marker| lower.contains(marker))
        && references_are_local(&lower, "href", true)
        && references_are_local(&lower, "url(", false)
}

/// Every `href="…"` attribute (including `xlink:href`) and CSS `url(…)` must
/// point at a fragment inside the document (or an inline `data:image/`).
fn references_are_local(lower: &str, marker: &str, attribute: bool) -> bool {
    let mut rest = lower;
    while let Some(at) = rest.find(marker) {
        rest = &rest[at + marker.len()..];
        let mut value = rest.trim_start();
        if attribute {
            let Some(after) = value.strip_prefix('=') else {
                continue;
            };
            value = after.trim_start();
        }
        let value = value.trim_start_matches(['"', '\'']).trim_start();
        if !(value.starts_with('#') || value.starts_with("data:image/")) {
            return false;
        }
    }
    true
}

#[cfg(test)]
pub(crate) fn test_png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    bytes.extend(width.to_be_bytes());
    bytes.extend(height.to_be_bytes());
    bytes.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_headers_and_dimensions_are_checked() {
        assert_eq!(validate(&test_png(256, 256)), Some("png"));
        assert_eq!(validate(&test_png(2048, 1)), Some("png"));
        assert_eq!(validate(&test_png(4096, 256)), None);
        assert_eq!(validate(&test_png(0, 256)), None);
        assert_eq!(validate(b"\x89PNG\r\n\x1a\nshort"), None);
        let mut wrong_chunk = test_png(16, 16);
        wrong_chunk[12..16].copy_from_slice(b"IDAT");
        assert_eq!(validate(&wrong_chunk), None);
        assert_eq!(validate(b"GIF89a"), None);
    }

    #[test]
    fn svgs_must_be_small_and_self_contained() {
        let ok = br##"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><use xlink:href="#a"/><rect fill="url(#g)"/></svg>"##;
        assert_eq!(validate(ok), Some("svg"));
        let inline = br#"<svg><image href="data:image/png;base64,AAAA"/></svg>"#;
        assert_eq!(validate(inline), Some("svg"));
        for bad in [
            &br#"<!DOCTYPE svg [<!ENTITY x SYSTEM "file:///etc/passwd">]><svg>&x;</svg>"#[..],
            br#"<svg><script>alert(1)</script></svg>"#,
            br#"<svg><image xlink:href="file:///etc/passwd"/></svg>"#,
            br#"<svg><image href = 'https://example.com/a.png'/></svg>"#,
            br#"<svg><rect style="fill:url(https://x/y)"/></svg>"#,
            br#"<svg><style>@import "https://x/y.css";</style></svg>"#,
            b"not an svg",
        ] {
            assert_eq!(validate(bad), None, "{}", String::from_utf8_lossy(bad));
        }
        let mut large = b"<svg>".to_vec();
        large.resize(MAX_SVG_BYTES as usize + 1, b' ');
        assert_eq!(validate(&large), None);
    }
}
