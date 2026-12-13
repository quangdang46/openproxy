//! Format + dimension sniffing over crafted byte fixtures (deterministic).
use openproxy_core::image_sniff::{
    ImageDimensions, ImageFormat, sniff_image_dimensions, sniff_image_format,
};

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut b = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    b.extend_from_slice(&[0, 0, 0, 13]); // IHDR chunk length (unchecked)
    b.extend_from_slice(b"IHDR");
    b.extend_from_slice(&width.to_be_bytes());
    b.extend_from_slice(&height.to_be_bytes());
    b
}

fn gif(header: &[u8; 6], width: u16, height: u16) -> Vec<u8> {
    let mut b = header.to_vec();
    b.extend_from_slice(&width.to_le_bytes());
    b.extend_from_slice(&height.to_le_bytes());
    b
}

/// SOI + SOF segment; trailing bytes satisfy the scanner's `offset+9 < len` guard.
fn jpeg_sof(marker: u8, width: u16, height: u16) -> Vec<u8> {
    let mut b = vec![0xff, 0xd8, 0xff, marker, 0x00, 0x11, 0x08];
    b.extend_from_slice(&height.to_be_bytes());
    b.extend_from_slice(&width.to_be_bytes());
    b.extend_from_slice(&[0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x11, 0x01]);
    b
}

fn webp_vp8x(width_minus_one: u32, height_minus_one: u32) -> Vec<u8> {
    let mut b = vec![0u8; 30];
    b[0..4].copy_from_slice(b"RIFF");
    b[8..12].copy_from_slice(b"WEBP");
    b[12..16].copy_from_slice(b"VP8X");
    b[24] = (width_minus_one & 0xff) as u8;
    b[25] = ((width_minus_one >> 8) & 0xff) as u8;
    b[26] = ((width_minus_one >> 16) & 0xff) as u8;
    b[27] = (height_minus_one & 0xff) as u8;
    b[28] = ((height_minus_one >> 8) & 0xff) as u8;
    b[29] = ((height_minus_one >> 16) & 0xff) as u8;
    b
}

// ---- format detection ----

#[test]
fn format_png_signature() {
    assert_eq!(sniff_image_format(&png(1, 1)), Some(ImageFormat::Png));
}

#[test]
fn format_jpeg_soi() {
    assert_eq!(
        sniff_image_format(&[0xff, 0xd8, 0xff]),
        Some(ImageFormat::Jpeg)
    );
    assert_eq!(
        sniff_image_format(&jpeg_sof(0xc0, 1, 1)),
        Some(ImageFormat::Jpeg)
    );
}

#[test]
fn format_gif87a_and_89a() {
    assert_eq!(
        sniff_image_format(&gif(b"GIF87a", 1, 1)),
        Some(ImageFormat::Gif)
    );
    assert_eq!(
        sniff_image_format(&gif(b"GIF89a", 1, 1)),
        Some(ImageFormat::Gif)
    );
}

#[test]
fn format_webp_riff() {
    assert_eq!(
        sniff_image_format(&webp_vp8x(0, 0)),
        Some(ImageFormat::Webp)
    );
}

#[test]
fn format_empty_and_truncated_are_none() {
    assert_eq!(sniff_image_format(&[]), None);
    assert_eq!(sniff_image_format(&[0x89]), None);
    // PNG guard needs >= 8 bytes even with a complete 4-byte signature.
    assert_eq!(sniff_image_format(&[0x89, 0x50, 0x4e, 0x47]), None);
    // JPEG guard needs >= 3 bytes.
    assert_eq!(sniff_image_format(&[0xff, 0xd8]), None);
    assert_eq!(sniff_image_format(b"GI"), None);
    // RIFF alone is not enough: WEBP tag at 8..12 required.
    assert_eq!(sniff_image_format(b"RIFF\x00\x00\x00\x00WEB"), None);
}

#[test]
fn format_mismatched_magic_is_none() {
    let mut bad_png = png(1, 1);
    bad_png[3] = 0x48; // 0x89504e48 != signature
    bad_png.extend_from_slice(&[0; 4]);
    assert_eq!(sniff_image_format(&bad_png), None);
    assert_eq!(sniff_image_format(&[0xff, 0xd9, 0xff]), None); // EOI, not SOI
    assert_eq!(
        sniff_image_format(b"GIF".as_slice()),
        Some(ImageFormat::Gif)
    );
    assert_eq!(sniff_image_format(b"GIX"), None);
    let mut riff_wave = webp_vp8x(0, 0);
    riff_wave[8..12].copy_from_slice(b"WAVE");
    assert_eq!(sniff_image_format(&riff_wave), None);
}

#[test]
fn format_as_str_and_display() {
    assert_eq!(ImageFormat::Png.as_str(), "png");
    assert_eq!(ImageFormat::Jpeg.as_str(), "jpeg");
    assert_eq!(ImageFormat::Gif.as_str(), "gif");
    assert_eq!(ImageFormat::Webp.as_str(), "webp");
    assert_eq!(format!("{}", ImageFormat::Png), "png");
    assert_eq!(format!("{}", ImageFormat::Webp), "webp");
}

// ---- dimensions ----

#[test]
fn dimensions_png_ihdr_big_endian() {
    assert_eq!(
        sniff_image_dimensions(&png(640, 480)),
        Some(ImageDimensions {
            width: 640,
            height: 480
        })
    );
    // Asymmetric values catch byte-order / field swaps.
    assert_eq!(
        sniff_image_dimensions(&png(0x0102, 0x0304)),
        Some(ImageDimensions {
            width: 0x0102,
            height: 0x0304
        })
    );
}

#[test]
fn dimensions_png_truncated_is_none() {
    let full = png(640, 480);
    assert_eq!(sniff_image_dimensions(&full[..23]), None); // height incomplete
    assert_eq!(sniff_image_format(&full[..23]), Some(ImageFormat::Png));
}

#[test]
fn dimensions_gif_little_endian() {
    assert_eq!(
        sniff_image_dimensions(&gif(b"GIF89a", 320, 200)),
        Some(ImageDimensions {
            width: 320,
            height: 200
        })
    );
    assert_eq!(
        sniff_image_dimensions(&gif(b"GIF87a", 0x0201, 0x0403)),
        Some(ImageDimensions {
            width: 0x0201,
            height: 0x0403
        })
    );
}

#[test]
fn dimensions_gif_truncated_is_none() {
    // Header + width only (8 bytes); guard needs >= 10.
    assert_eq!(sniff_image_dimensions(&gif(b"GIF89a", 320, 200)[..8]), None);
}

#[test]
fn dimensions_jpeg_sof0_big_endian() {
    assert_eq!(
        sniff_image_dimensions(&jpeg_sof(0xc0, 640, 480)),
        Some(ImageDimensions {
            width: 640,
            height: 480
        })
    );
}

#[test]
fn dimensions_jpeg_other_sof_markers() {
    for marker in [0xc1, 0xc2, 0xc9, 0xcf] {
        assert_eq!(
            sniff_image_dimensions(&jpeg_sof(marker, 17, 19)),
            Some(ImageDimensions {
                width: 17,
                height: 19
            }),
            "marker {marker:#04x}"
        );
    }
}

#[test]
fn dimensions_jpeg_non_sof_marker_is_not_a_frame() {
    // 0xC4 (DHT) is excluded from the SOF ranges; scanner skips past it -> None.
    assert_eq!(sniff_image_dimensions(&jpeg_sof(0xc4, 640, 480)), None);
}

#[test]
fn dimensions_jpeg_skips_segments_before_sof() {
    let mut b = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10];
    b.extend_from_slice(b"JFIF\0"); // APP0 payload...
    b.extend_from_slice(&[0; 9]); // ...14 bytes total, segment length 16
    b.extend_from_slice(&jpeg_sof(0xc2, 1024, 768)[2..]); // SOF2 without SOI
    assert_eq!(
        sniff_image_dimensions(&b),
        Some(ImageDimensions {
            width: 1024,
            height: 768
        })
    );
}

#[test]
fn dimensions_jpeg_without_sof_is_none() {
    assert_eq!(sniff_image_dimensions(&[]), None);
    assert_eq!(sniff_image_dimensions(&[0xff, 0xd8]), None);
    assert_eq!(
        sniff_image_dimensions(&[0xff, 0xd8, 0xff, 0xe0, 0x00, 0x02]),
        None
    );
}

#[test]
fn dimensions_webp_vp8x_minus_one_le24() {
    assert_eq!(
        sniff_image_dimensions(&webp_vp8x(799, 599)),
        Some(ImageDimensions {
            width: 800,
            height: 600
        })
    );
}

#[test]
fn dimensions_unrecognized_is_none() {
    assert_eq!(sniff_image_dimensions(&[0u8; 32]), None);
    assert_eq!(sniff_image_dimensions(b"not an image at all........"), None);
}

#[test]
fn dimensions_to_value_shape() {
    let dims = ImageDimensions {
        width: 640,
        height: 480,
    };
    let value = dims.to_value();
    assert_eq!(value, serde_json::json!({ "width": 640, "height": 480 }));
    assert_eq!(value["width"], 640);
    assert_eq!(value["height"], 480);
}
