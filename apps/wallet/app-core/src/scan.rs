//! QR scanning (ADR 0028). The web view turns a camera frame or a picture
//! into greyscale pixels; reading the code happens here, in Rust, with
//! `rxing`'s port of the zxing-cpp QR reader. What a code says is hostile
//! input: it is size-capped here, and the caller then puts it through the
//! same checks as pasted text.
//!
//! Frames are kept small on purpose: on a picture crafted to be full of
//! fake corner patterns the reader's work grows steeply with size. At this
//! cap the measured worst case is about 6 seconds of one core (ADR 0028);
//! normal codes take milliseconds. Scans run one at a time, so a crafted
//! picture only makes its own scan slow.

use std::panic::{catch_unwind, AssertUnwindSafe};

use rxing::common::HybridBinarizer;
use rxing::qrcode::cpp_port::QrReader;
use rxing::{BinaryBitmap, Luma8LuminanceSource, Reader};

use crate::UserError;

/// Largest frame side accepted, in pixels. The UI scales down to this.
pub const MAX_SCAN_SIDE: usize = 480;
/// Longest text accepted from a code (a payment link's own cap).
pub const MAX_SCAN_TEXT: usize = 2_000;

/// Reads the QR code in a greyscale frame (one byte per pixel, rows top to
/// bottom). `None` when the frame holds no readable code, which is normal
/// while a camera is still being aimed.
pub fn decode_frame(
    width: usize,
    height: usize,
    pixels: &[u8],
) -> Result<Option<String>, UserError> {
    if width == 0 || height == 0 || width > MAX_SCAN_SIDE || height > MAX_SCAN_SIDE {
        return Err(format!(
            "the picture must be between 1 and {MAX_SCAN_SIDE} pixels on each side"
        ));
    }
    if pixels.len() != width * height {
        return Err("the picture data does not match its size".into());
    }
    // Both sides are at most MAX_SCAN_SIDE, so they fit in u32.
    let (w, h) = (width as u32, height as u32);
    // The reader is third-party code fed hostile pixels: a panic inside it
    // becomes a plain "could not read" instead of a stuck scan.
    let text = catch_unwind(AssertUnwindSafe(|| {
        let source = Luma8LuminanceSource::new(pixels.to_vec(), w, h).ok()?;
        let mut bitmap = BinaryBitmap::new(HybridBinarizer::new(source));
        // Not rxing's older `QRCodeReader`: its code finder misses about
        // 3% of perfectly drawn codes (ADR 0028).
        QrReader
            .decode(&mut bitmap)
            .ok()
            .map(|found| found.getText().to_string())
    }))
    .map_err(|_| "this picture could not be read".to_string())?;
    match text {
        Some(text) if text.chars().count() > MAX_SCAN_TEXT => {
            Err("this QR code holds far more than an address or payment link".into())
        }
        other => Ok(other),
    }
}
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use qrcode::{Color, QrCode};

    /// A QR code drawn as a greyscale frame: `scale` pixels per module and a
    /// four-module white border, as a screen or printer would show it.
    pub(crate) fn frame(text: &str, scale: usize) -> (usize, Vec<u8>) {
        let code = QrCode::new(text.as_bytes()).unwrap();
        let modules = code.width();
        let colors = code.to_colors();
        let side = (modules + 8) * scale;
        let mut pixels = vec![255u8; side * side];
        for y in 0..side {
            for x in 0..side {
                let (mx, my) = ((x / scale) as isize - 4, (y / scale) as isize - 4);
                if mx >= 0 && my >= 0 && (mx as usize) < modules && (my as usize) < modules {
                    let dark = colors[my as usize * modules + mx as usize] == Color::Dark;
                    pixels[y * side + x] = if dark { 0 } else { 255 };
                }
            }
        }
        (side, pixels)
    }

    #[test]
    fn reads_what_was_drawn() {
        let (side, pixels) = frame("hello keystead", 4);
        assert_eq!(
            decode_frame(side, side, &pixels),
            Ok(Some("hello keystead".into()))
        );
    }

    /// The bug behind the switch of reader (ADR 0028): about 3% of clean
    /// codes were not found at all. Every one of these must read.
    #[test]
    fn reads_every_payment_link_it_is_shown() {
        let hrp = keystead_consensus::Network::Regtest.params().hrp;
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut missed = Vec::new();
        for _ in 0..150 {
            let mut lock = [0u8; 32];
            for byte in lock.iter_mut() {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                *byte = state as u8;
            }
            let address = keystead_common::address::encode(hrp, &lock).unwrap();
            for text in [
                address.clone(),
                format!("keystead:{address}?amount=2.5&message=Lunch"),
            ] {
                for scale in [2, 3] {
                    let (side, pixels) = frame(&text, scale);
                    if decode_frame(side, side, &pixels) != Ok(Some(text.clone())) {
                        missed.push((scale, text.clone()));
                    }
                }
            }
        }
        assert!(missed.is_empty(), "{} missed: {:?}", missed.len(), missed);
    }

    #[test]
    fn reads_rotated_and_noisy_codes() {
        let (side, pixels) = frame("rotated", 5);
        // A quarter turn.
        let mut turned = vec![0u8; side * side];
        for y in 0..side {
            for x in 0..side {
                turned[x * side + (side - 1 - y)] = pixels[y * side + x];
            }
        }
        assert_eq!(
            decode_frame(side, side, &turned),
            Ok(Some("rotated".into()))
        );
        // Grey instead of black and white, with a little speckle.
        let noisy: Vec<u8> = pixels
            .iter()
            .enumerate()
            .map(|(i, &p)| {
                let base = if p == 0 { 60 } else { 200 };
                base + ((i * 7919) % 23) as u8
            })
            .collect();
        assert_eq!(decode_frame(side, side, &noisy), Ok(Some("rotated".into())));
    }

    #[test]
    fn refuses_bad_frames_and_finds_nothing_in_noise() {
        assert!(decode_frame(0, 10, &[]).is_err());
        assert!(decode_frame(MAX_SCAN_SIDE + 1, 1, &vec![0; MAX_SCAN_SIDE + 1]).is_err());
        assert!(decode_frame(1, MAX_SCAN_SIDE + 1, &vec![0; MAX_SCAN_SIDE + 1]).is_err());
        assert!(decode_frame(10, 10, &[0; 99]).is_err());
        let noise: Vec<u8> = (0..200 * 200)
            .map(|i: usize| ((i * 2_654_435_761) >> 13) as u8)
            .collect();
        assert_eq!(decode_frame(200, 200, &noise), Ok(None));
        assert_eq!(decode_frame(50, 50, &[255; 2_500]), Ok(None));
        // A code holding far more than a payment link is refused.
        let (side, pixels) = frame(&"x".repeat(MAX_SCAN_TEXT + 1), 2);
        assert!(decode_frame(side, side, &pixels)
            .unwrap_err()
            .contains("far more"));
    }

    /// A frame tiled with finder-pattern look-alikes. `module` pixels per
    /// module, `pitch` modules apart, every other row shifted by
    /// `shift_half` half a pitch.
    pub(crate) fn lattice(side: usize, module: usize, pitch: usize, shift_half: bool) -> Vec<u8> {
        let mut pixels = vec![255u8; side * side];
        let pitch = pitch * module;
        for y in 0..side {
            for x in 0..side {
                let shift = if shift_half && (y / pitch) % 2 == 1 {
                    pitch / 2
                } else {
                    0
                };
                let (cx, cy) = (((x + shift) % pitch) / module, (y % pitch) / module);
                if cx < 7 && cy < 7 {
                    let ring = cx.min(cy).min(6 - cx).min(6 - cy);
                    if ring != 1 {
                        pixels[y * side + x] = 0;
                    }
                }
            }
        }
        pixels
    }

    /// The worst cases measured for ADR 0028 stay bounded: frames at the
    /// size cap tiled with fake corner patterns, and stripes in the corner
    /// pattern's 1:1:3:1:1 ratio both ways.
    #[test]
    fn crafted_worst_case_frames_are_bounded() {
        let side = MAX_SCAN_SIDE;
        let ratio = [true, false, true, true, true, false, true, false];
        let stripes: Vec<u8> = (0..side * side)
            .map(|i| {
                if ratio[(i % side) % 8] && ratio[(i / side) % 8] {
                    0
                } else {
                    255
                }
            })
            .collect();
        for (name, pixels) in [
            ("lattice", lattice(side, 1, 9, false)),
            ("packed lattice", lattice(side, 1, 8, true)),
            ("stripes", stripes),
        ] {
            let started = std::time::Instant::now();
            assert_eq!(decode_frame(side, side, &pixels), Ok(None), "{name}");
            // About 6 s measured at worst; room for slower machines.
            assert!(
                started.elapsed() < std::time::Duration::from_secs(20),
                "{name}: {:?}",
                started.elapsed()
            );
        }
    }
}
