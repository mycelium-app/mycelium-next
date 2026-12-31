#![allow(clippy::unwrap_used)]

use qrcode::{Color, QrCode};
use runtime_viewer::{Scanned, scan};

const DOT: usize = 6;
const MARGIN: usize = 40;

struct Picture {
    pixels: Vec<u8>,
    width: usize,
    height: usize,
    stride: usize,
}

/// A picture as a camera gives it, with unused bytes at the end of each line.
fn picture_of(text: &str) -> Picture {
    let code = QrCode::new(text).unwrap();
    let side = code.width() * DOT + 2 * MARGIN;
    let stride = side + 24;
    let mut pixels = vec![200; stride * side];
    for y in 0..code.width() * DOT {
        for x in 0..code.width() * DOT {
            if code[(x / DOT, y / DOT)] == Color::Dark {
                pixels[(y + MARGIN) * stride + x + MARGIN] = 30;
            }
        }
    }

    Picture {
        pixels,
        width: side,
        height: side,
        stride,
    }
}

#[test]
fn reads_the_code_and_the_name_of_the_computer() {
    let code = format!(
        "1.{}.{}.https://relay.example.com",
        "a".repeat(64),
        "b".repeat(32)
    );
    let Picture {
        pixels,
        width,
        height,
        stride,
    } = picture_of(&format!("{code}\natlas"));

    let scanned = scan(&pixels, width, height, stride);

    let expected = Scanned {
        code,
        computer: Some("atlas".to_owned()),
    };
    assert_eq!(scanned, Some(expected));
}

#[test]
fn a_picture_without_a_code_or_cut_short_has_nothing() {
    let Picture {
        pixels,
        width,
        height,
        stride,
    } = picture_of("anything");

    assert_eq!(
        scan(&vec![200; stride * height], width, height, stride),
        None
    );
    assert_eq!(
        scan(&pixels[..pixels.len() / 2], width, height, stride),
        None
    );
    assert_eq!(scan(&[], 0, 0, 0), None);
}

#[test]
fn a_pasted_code_has_no_name() {
    let pasted = Scanned::from_text("  1.abc.def.\n");

    assert_eq!(pasted.code, "1.abc.def.");
    assert_eq!(pasted.computer, None);
}
