//! Decoding each supported format from small fixture files.

use luma_image::{DecodeError, Image, decode_raster as decode};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn close(a: [u8; 4], b: [u8; 4], tolerance: u8) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= tolerance)
}

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const CLEAR: [u8; 4] = [0, 0, 0, 0];
const WHITE: [u8; 4] = [255, 255, 255, 255];

/// The 4x2 test pattern, exactly (lossless formats).
fn assert_pattern(img: &Image, half_red: [u8; 4]) {
    assert_eq!((img.width, img.height), (4, 2));
    assert_eq!(img.pixels.len(), 4 * 2 * 4);
    let expected = [
        [RED, GREEN, BLUE, CLEAR],
        [WHITE, [0, 0, 0, 255], half_red, [128, 128, 128, 255]],
    ];
    for (y, row) in expected.iter().enumerate() {
        for (x, want) in row.iter().enumerate() {
            assert_eq!(img.pixel(x as u32, y as u32), Some(*want), "({x},{y})");
        }
    }
}

#[test]
fn png_is_premultiplied() {
    let img = decode(&fixture("tiny.png"), Some("image/png")).unwrap();
    // 50%-transparent red becomes (128, 0, 0, 128) once premultiplied.
    assert_pattern(&img, [128, 0, 0, 128]);
}

#[test]
fn webp_lossless() {
    let img = decode(&fixture("tiny.webp"), None).unwrap();
    assert_pattern(&img, [128, 0, 0, 128]);
}

#[test]
fn avif_lossy_with_alpha() {
    // 8×8: left half opaque red, right half half-transparent blue.
    let img = decode(&fixture("tiny.avif"), Some("image/avif")).unwrap();
    assert_eq!((img.width, img.height), (8, 8));
    let close = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 6);
    assert!(close(img.pixel(1, 1).unwrap(), [255, 0, 0, 255]));
    // Premultiplied: blue at half alpha.
    assert!(close(img.pixel(6, 6).unwrap(), [0, 0, 128, 128]));
}

#[test]
fn gif_without_a_colour_table_is_transparent() {
    // The 1×1 placeholder many sites use for lazy images.
    let bytes = [
        0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x70, 0x00, 0x00, 0x21, 0xf9,
        0x04, 0x01, 0x00, 0x00, 0x00, 0x00, 0x2c, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00,
        0x00, 0x02, 0x02, 0x44, 0x01, 0x00, 0x3b,
    ];
    let img = decode(&bytes, None).unwrap();
    assert_eq!((img.width, img.height), (1, 1));
    assert_eq!(img.pixel(0, 0), Some([0, 0, 0, 0]));
}

#[test]
fn gif_with_transparency() {
    let img = decode(&fixture("tiny.gif"), None).unwrap();
    assert_eq!((img.width, img.height), (4, 2));
    assert_eq!(img.pixel(0, 0), Some(RED));
    assert_eq!(img.pixel(2, 0), Some(BLUE));
    assert_eq!(
        img.pixel(3, 0).unwrap()[3],
        0,
        "transparent stays transparent"
    );
    assert_eq!(img.pixel(0, 1), Some(WHITE));
}

#[test]
fn jpeg_is_close() {
    let img = decode(&fixture("tiny.jpg"), None).unwrap();
    assert_eq!((img.width, img.height), (16, 8));
    assert!(
        close(img.pixel(2, 4).unwrap(), RED, 12),
        "{:?}",
        img.pixel(2, 4)
    );
    assert!(
        close(img.pixel(13, 4).unwrap(), BLUE, 12),
        "{:?}",
        img.pixel(13, 4)
    );
}

#[test]
fn animated_gif_uses_the_first_frame() {
    let img = decode(&fixture("anim.gif"), None).unwrap();
    assert_eq!((img.width, img.height), (2, 2));
    assert_eq!(img.pixel(1, 1), Some(RED));
}

#[test]
fn signature_beats_a_wrong_content_type() {
    let img = decode(&fixture("tiny.png"), Some("image/jpeg")).unwrap();
    assert_eq!((img.width, img.height), (4, 2));
}

#[test]
fn truncated_files_fail_cleanly() {
    for name in [
        "tiny.png",
        "tiny.jpg",
        "tiny.gif",
        "tiny.webp",
        "tiny.avif",
        "anim.gif",
    ] {
        let bytes = fixture(name);
        for len in 0..bytes.len() {
            match decode(&bytes[..len], None) {
                Ok(img) => assert!(img.width > 0 && img.height > 0, "{name}[..{len}]"),
                Err(DecodeError::Invalid(_) | DecodeError::Unsupported(_)) => {}
                Err(e) => panic!("{name}[..{len}]: {e:?}"),
            }
        }
    }
}

#[test]
fn corrupted_files_never_panic() {
    // Flip bytes throughout each fixture; any result but a panic is fine.
    for name in [
        "tiny.png",
        "tiny.jpg",
        "tiny.gif",
        "tiny.webp",
        "tiny.avif",
        "anim.gif",
    ] {
        let original = fixture(name);
        for i in 0..original.len() {
            for flip in [0x01, 0x80, 0xFF] {
                let mut bytes = original.clone();
                bytes[i] ^= flip;
                if let Ok(img) = decode(&bytes, None) {
                    assert_eq!(
                        img.pixels.len() as u64,
                        u64::from(img.width) * u64::from(img.height) * 4
                    );
                }
            }
        }
    }
}
