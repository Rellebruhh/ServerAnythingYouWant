//! Pairing codes as pictures. The terminal shows one, and the app on a phone finds it in what
//! its camera sees.

use std::thread;

use qrcodegen::{QrCode, QrCodeEcc};
use rqrr::PreparedImage;

use crate::code::PairingCode;

/// How much empty space cameras need around a code, in its own points.
const MARGIN: i32 = 4;

/// Black on white, whatever the terminal usually has.
const COLOURS: &str = "\u{1b}[38;5;16;48;5;231m";
const USUAL_COLOURS: &str = "\u{1b}[0m";

/// Draws a code for a terminal with this many columns and rows, or nothing if it doesn't fit.
/// It ends with a line break.
#[must_use]
pub fn draw(code: &PairingCode, columns: usize, rows: usize) -> Option<String> {
    // Large letters need fewer points.
    let code = code.to_string().to_ascii_uppercase();
    let code = QrCode::encode_text(&code, QrCodeEcc::Low).ok()?;
    let side = usize::try_from(code.size().saturating_add(MARGIN.saturating_mul(2))).ok()?;
    // The cursor needs a line, too.
    (side <= columns && side.div_ceil(2) < rows).then(|| text(&code))
}

/// Two rows of points fit in each line of text.
fn text(code: &QrCode) -> String {
    let all = || 0_i32.saturating_sub(MARGIN)..code.size().saturating_add(MARGIN);
    let line = |upper: i32| {
        let points = all().map(|column| {
            let is_dark = |row| code.get_module(column, row);
            match (is_dark(upper), is_dark(upper.saturating_add(1))) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            }
        });
        let points: String = points.collect();
        format!("{COLOURS}{points}{USUAL_COLOURS}\n")
    };
    all().step_by(2).map(line).collect()
}

/// Finds a pairing code in a picture. It has one byte for each point, which says how bright
/// that is, line after line.
#[must_use]
pub fn find(picture: &[u8], width: usize) -> Option<String> {
    let height = picture.len().checked_div(width)?;
    if height == 0 {
        return None;
    }
    // A picture can show anything. If that is too much for the library, only this thread ends.
    thread::scope(|scope| {
        let search = scope.spawn(|| search(picture, width, height));
        search.join().ok().flatten()
    })
}

/// The same as [`find`], but it may panic.
fn search(picture: &[u8], width: usize, height: usize) -> Option<String> {
    let brightness = |column: usize, row: usize| {
        let place = row.checked_mul(width)?.checked_add(column)?;
        picture.get(place).copied()
    };
    let mut picture = PreparedImage::prepare_from_greyscale(width, height, |column, row| {
        brightness(column, row).unwrap_or_default()
    });
    let grids = picture.detect_grids();
    let mut texts = grids.iter().filter_map(|grid| Some(grid.decode().ok()?.1));
    texts.find(|text| text.parse::<PairingCode>().is_ok())
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "a wrong sum in a test only fails the test"
)]
mod tests {
    use super::*;

    const SHORT: &str = "sayw1aercsmbdspiz5cjklk2bj5rzg6vrzvmvmuzw7nac7esxwmxs6lwu4brv3g37shgjqtdanezoj\
                         iv5uaiep4aaaajb7q";

    /// A code with this many addresses, which make it longer.
    fn code(addresses: usize) -> PairingCode {
        let mut code: PairingCode = SHORT.parse().unwrap();
        let first = *code.addresses.first().unwrap();
        code.addresses = (0..addresses)
            .map(|n| match n {
                0 => first,
                _ => format!("[2001:db8:{n}:2:3:4:5:6]:8700").parse().unwrap(),
            })
            .collect();
        code
    }

    /// What a camera sees of the terminal: each point of the code is this many points wide. As
    /// most terminals are, it is dark around the code.
    fn photograph(drawing: &str, size: usize) -> (Vec<u8>, usize) {
        const DARK: u8 = 20;
        let edge = vec![DARK; size * 6];
        let mut rows = Vec::new();
        for line in drawing.lines() {
            let line = line.strip_prefix(COLOURS).unwrap();
            let line = line.strip_suffix(USUAL_COLOURS).unwrap();
            for part in ["▀█", "▄█"] {
                let points = line
                    .chars()
                    .flat_map(|c| vec![if part.contains(c) { DARK } else { 230 }; size]);
                let row = edge.iter().copied().chain(points).chain(edge.clone());
                rows.extend(vec![row.collect::<Vec<u8>>(); size]);
            }
        }
        let width = rows.first().unwrap().len();
        let edge = vec![DARK; width * size * 6];
        ([edge.clone(), rows.concat(), edge].concat(), width)
    }

    /// The same picture, turned to the right by a quarter.
    fn turned(picture: &[u8], width: usize) -> (Vec<u8>, usize) {
        let height = picture.len() / width;
        let lines = (0..width).flat_map(|column| {
            let points = (0..height).rev().map(move |row| row * width + column);
            points.map(|place| picture[place])
        });
        (lines.collect(), height)
    }

    #[test]
    fn a_phone_can_read_what_the_terminal_shows() {
        for addresses in [1, 4, 8] {
            let code = code(addresses);
            let drawing = draw(&code, 80, 40).unwrap();
            assert!(drawing.lines().count() < 35, "{}", drawing.lines().count());
            for size in [3, 8] {
                let (mut picture, mut width) = photograph(&drawing, size);
                // The cameras of phones are built in sideways.
                for quarters in 0..4 {
                    let found = find(&picture, width).and_then(|text| text.parse().ok());
                    let how =
                        format!("{addresses} addresses, size {size}, turned {quarters} times");
                    assert_eq!(found, Some(code.clone()), "{how}");
                    (picture, width) = turned(&picture, width);
                }
            }
        }
    }

    #[test]
    fn a_small_terminal_shows_no_part_of_it() {
        let code = code(1);
        let drawing = draw(&code, 80, 40).unwrap();
        let rows = drawing.lines().count();
        let first = drawing.lines().next().unwrap();
        let columns = first.chars().count() - COLOURS.len() - USUAL_COLOURS.len();
        // What the user types next needs a line of its own.
        assert!(draw(&code, columns, rows + 1).is_some());
        assert_eq!(draw(&code, columns - 1, rows + 1), None);
        assert_eq!(draw(&code, columns, rows), None);
    }

    /// Fuzzing found it. The library then stops with "assertion failed: x <= `i32::MAX`".
    #[test]
    fn a_picture_that_is_too_much_for_the_library_is_ignored() {
        const SIZE: usize = 3;
        let found = include_bytes!("../../../fuzz/seeds/picture/too-much");
        let (width, points) = found.split_first().unwrap();
        let width = usize::from(*width);
        let points = points
            .iter()
            .flat_map(|byte| (0..8).map(move |bit| if byte >> bit & 1 == 1 { 30 } else { 220 }));
        let points: Vec<u8> = points.collect();
        let mut picture = Vec::new();
        for line in points.chunks_exact(width) {
            let line: Vec<u8> = line.iter().flat_map(|point| [*point; SIZE]).collect();
            picture.extend(line.repeat(SIZE));
        }
        let (width, height) = (width * SIZE, picture.len() / width / SIZE);
        assert!(
            thread::spawn({
                let picture = picture.clone();
                move || search(&picture, width, height)
            })
            .join()
            .is_err(),
            "the library copes with it now, so this test shows nothing"
        );
        assert_eq!(find(&picture, width), None);
    }

    #[test]
    fn other_pictures_are_ignored() {
        assert_eq!(find(&[], 0), None);
        assert_eq!(find(&[], 10), None);
        assert_eq!(find(&vec![200; 640 * 480], 640), None);
        let other = QrCode::encode_text("https://example.com", QrCodeEcc::Low);
        let (picture, width) = photograph(&text(&other.unwrap()), 4);
        assert_eq!(find(&picture, width), None);
    }
}
