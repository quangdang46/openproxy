#![forbid(unsafe_code)]

//! PNG/JPEG/GIF/WebP format + dimension sniffing.
//!
//! Real-Rust port of the pure half of 9router
//! `open-sse/executors/chatgpt-web/imageSniff.js` (`sniffImageFormat` /
//! scaffold. Reference behavior: the preserved original
//! `js/9router/open-sse/executors/chatgpt-web/.imageSniff.orig.js`.
//!
//! The JS functions accept any Buffer-like receiver (`Buffer`,
//! `Uint8Array`, plain arrays, strings) and dispatch on its methods;
//! real callers always pass an image `Buffer`. The typed API is
//! `&[u8]` with Node `Buffer` semantics (`readUInt*BE/LE`,
//! `toString("ascii", s, e)` masking each byte with `0x7f`).
//!
//! `MAX_IMAGE_DECODE_EDGE` / `MAX_IMAGE_PIXELS` stay JS literals in the
//! wrapper (`js/9router/.../imageSniff.js`).
//!
//! API.
//!
//! Documented divergences from the JS original (`INTENTIONAL_CHANGE`
//! candidates — see docs/migration/real-crate-migration.md):
//! - **Buffer-only input.** JS accepts `Uint8Array` (`$bytes`), plain
//!   arrays, strings, numbers, `null`/`undefined` — each with its own
//!   `toString`/indexing/`readUInt*` semantics (a `Uint8Array` has no
//!   `readUInt32BE`, so `sniffImageFormat` throws `TypeError` on ≥8-byte
//!   inputs; a plain array's `toString` joins with `,` so GIF/WebP magic
//!   never matches). `&[u8]` always behaves like a `Buffer`. Corpus
//!   cases exercising non-`$buffer` receivers are skipped in
//!   `tests/recorded.rs`.
//! - **Infallible.** Every JS `RangeError`/`TypeError` path is either a
//!   non-Buffer receiver (unrepresentable) or a bounds violation the
//!   length guards make unreachable.
//! - **`{width, height}` key order.** The JS jpeg branch returns the
//!   literal `{ height, width }` (different JSON key order than the
//!   other three formats). [`ImageDimensions`] is a struct; field order
//!   is not observable through the typed API.
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/.../imageSniff.js` keep working during the JS→Rust
//! transition. They are slated for deletion — see the feature comment
//! in `Cargo.toml`.

// module keeps the scaffold's unsafe-free code too, but the feature is
// transitional; `#![forbid(unsafe_code)]` is intentionally not asserted
// crate-wide (see the max-tokens/error-utils precedent).

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    /// PNG (`‰PNG` signature `89 50 4E 47`).
    Png,
    /// JPEG (`FF D8` SOI marker).
    Jpeg,
    /// GIF (`"GIF"` magic).
    Gif,
    /// WebP (`"RIFF"…"WEBP"`).
    Webp,
}

impl ImageFormat {
    /// The JS return string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Gif => "gif",
            Self::Webp => "webp",
        }
    }
}

impl std::fmt::Display for ImageFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageDimensions {
    /// Header width in pixels.
    pub width: u32,
    /// Header height in pixels.
    pub height: u32,
}

impl ImageDimensions {
    /// The JS-shaped `{ "width": w, "height": h }` object.
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::json!({ "width": self.width, "height": self.height })
    }
}

/// Node `Buffer#readUInt{8,16,32}{BE,LE}` over a pre-bounded slice.
/// All call sites length-guard before reading (the JS original would
/// throw `RangeError` otherwise — unreachable here).
fn read_uint(data: &[u8], offset: usize, size: usize, be: bool) -> u64 {
    debug_assert!(offset + size <= data.len());
    let mut n = 0u64;
    if be {
        for k in 0..size {
            n = (n << 8) | data[offset + k] as u64;
        }
    } else {
        for k in (0..size).rev() {
            n = (n << 8) | data[offset + k] as u64;
        }
    }
    n
}

/// `Buffer#toString("ascii", start, end)` — each byte masked with
/// `0x7f` (Node's ASCII decode clears the high bit), then decoded as
/// UTF-8 (always valid: every byte is ≤ `0x7f`).
///
/// `start`/`end` are already JS-`slice`-clamped by the callers' length
/// guards; `begin > end` yields an empty string like JS.
fn ascii(data: &[u8], start: usize, end: usize) -> String {
    if start >= end || start >= data.len() {
        return String::new();
    }
    let end = end.min(data.len());
    let masked: Vec<u8> = data[start..end].iter().map(|b| b & 0x7f).collect();
    // Every byte ≤ 0x7f is valid single-byte UTF-8.
    String::from_utf8(masked).unwrap_or_default()
}

fn png_dimensions(b: &[u8]) -> Option<ImageDimensions> {
    if b.len() < 24 || read_uint(b, 0, 4, true) != 0x89504e47 {
        return None;
    }
    Some(ImageDimensions {
        width: read_uint(b, 16, 4, true) as u32,
        height: read_uint(b, 20, 4, true) as u32,
    })
}

fn gif_dimensions(b: &[u8]) -> Option<ImageDimensions> {
    if b.len() < 10 || ascii(b, 0, 3) != "GIF" {
        return None;
    }
    Some(ImageDimensions {
        width: read_uint(b, 6, 2, false) as u32,
        height: read_uint(b, 8, 2, false) as u32,
    })
}

fn webp_dimensions(b: &[u8]) -> Option<ImageDimensions> {
    if b.len() < 30 || ascii(b, 0, 4) != "RIFF" || ascii(b, 8, 12) != "WEBP" {
        return None;
    }
    let chunk = ascii(b, 12, 16);
    if chunk == "VP8X" {
        // bytes[24..30] bit reads — `bytes[i] | (bytes[i+1] << 8) | …`.
        let w = 1u32
            .wrapping_add((b[24] as u32 | (b[25] as u32) << 8 | (b[26] as u32) << 16) & 0xffffff);
        let h = 1u32
            .wrapping_add((b[27] as u32 | (b[28] as u32) << 8 | (b[29] as u32) << 16) & 0xffffff);
        return Some(ImageDimensions {
            width: w,
            height: h,
        });
    }
    if chunk == "VP8 " {
        return Some(ImageDimensions {
            width: (read_uint(b, 26, 2, false) as u32) & 0x3fff,
            height: (read_uint(b, 28, 2, false) as u32) & 0x3fff,
        });
    }
    if chunk == "VP8L" {
        if b.len() < 25 {
            return None;
        }
        let bits = read_uint(b, 21, 4, false) as u32;
        return Some(ImageDimensions {
            width: (bits & 0x3fff) + 1,
            height: ((bits >> 14) & 0x3fff) + 1,
        });
    }
    None
}

fn jpeg_dimensions(b: &[u8]) -> Option<ImageDimensions> {
    if b.len() < 4 || b[0] != 0xff || b[1] != 0xd8 {
        return None;
    }
    let mut offset = 2usize;
    while offset + 9 < b.len() {
        if b[offset] != 0xff {
            offset += 1;
            continue;
        }
        let marker = b[offset + 1];
        // SOF0..SOF15 except DHT(JPEG_DAC), JPG, DHT, DNL variants —
        // the JS range checks on the raw marker byte.
        let is_sof = matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf);
        if is_sof {
            // JS literal returns { height, width } — see module docs.
            return Some(ImageDimensions {
                width: read_uint(b, offset + 7, 2, true) as u32,
                height: read_uint(b, offset + 5, 2, true) as u32,
            });
        }
        if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            offset += 2;
            continue;
        }
        offset += 2 + read_uint(b, offset + 2, 2, true) as usize;
    }
    None
}

/// `sniffImageFormat(bytes)` → the container format or `None`.
///
/// Checks in JS order: PNG signature → JPEG SOI → `"GIF"` →
/// `"RIFF"…"WEBP"`.
pub fn sniff_image_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.len() >= 8 && read_uint(bytes, 0, 4, true) == 0x89504e47 {
        return Some(ImageFormat::Png);
    }
    if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 {
        return Some(ImageFormat::Jpeg);
    }
    if bytes.len() >= 3 && ascii(bytes, 0, 3) == "GIF" {
        return Some(ImageFormat::Gif);
    }
    if bytes.len() >= 12 && ascii(bytes, 0, 4) == "RIFF" && ascii(bytes, 8, 12) == "WEBP" {
        return Some(ImageFormat::Webp);
    }
    None
}

/// `sniffImageDimensions(bytes)` → dimensions or `None`.
///
/// Tries `png → jpeg → gif → webp` (the JS `??` chain order — first
/// non-null wins).
pub fn sniff_image_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    png_dimensions(bytes)
        .or_else(|| jpeg_dimensions(bytes))
        .or_else(|| gif_dimensions(bytes))
        .or_else(|| webp_dimensions(bytes))
}
