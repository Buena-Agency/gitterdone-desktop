// The unread-notification counter on the app icon, like Slack's.
//
// macOS (and Linux) draw the number themselves: `set_badge_count` puts it on the
// Dock tile. Windows has no badge API for desktop apps, only a small "overlay"
// image on the taskbar button, so we draw that image here: a red dot with the
// count in white, "9+" above nine (the overlay is shown at 16×16 px).

/// The web app sends whatever it counted; anything above this is shown as this.
pub const MAX_COUNT: u32 = 9999;

/// Side of the square overlay image, in pixels. Windows scales it down.
#[cfg_attr(not(windows), allow(dead_code))]
pub const OVERLAY_SIZE: u32 = 32;

#[cfg_attr(not(windows), allow(dead_code))]
const RED: [u8; 3] = [0xE0, 0x1E, 0x3C];

// A 3×5 pixel font: each row is three bits, left pixel first.
#[cfg_attr(not(windows), allow(dead_code))]
fn glyph(ch: char) -> [u8; 5] {
    match ch {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b001, 0b001, 0b001],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        '+' => [0b000, 0b010, 0b111, 0b010, 0b000],
        _ => [0; 5],
    }
}

/// What the Windows overlay says for a count: "1"–"9", then "9+".
#[cfg_attr(not(windows), allow(dead_code))]
pub fn overlay_label(count: u32) -> String {
    if count > 9 { "9+".to_string() } else { count.to_string() }
}

/// The Windows overlay for a count above zero, as RGBA rows of OVERLAY_SIZE pixels.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn overlay_rgba(count: u32) -> Vec<u8> {
    let size = OVERLAY_SIZE as usize;
    let mut rgba = vec![0u8; size * size * 4];

    // The red dot, with a soft edge so it isn't jagged once scaled down.
    let centre = size as f32 / 2.0;
    let radius = centre - 0.5;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 + 0.5 - centre;
            let dy = y as f32 + 0.5 - centre;
            let coverage = (radius + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            let i = (y * size + x) * 4;
            rgba[i..i + 3].copy_from_slice(&RED);
            rgba[i + 3] = (coverage * 255.0).round() as u8;
        }
    }

    // The count in white, as large as fits inside the dot.
    let label: Vec<char> = overlay_label(count).chars().collect();
    let scale = if label.len() == 1 { 4 } else { 3 };
    let columns = label.len() * 3 + (label.len() - 1); // one blank column between glyphs
    let left = (size - columns * scale) / 2;
    let top = (size - 5 * scale) / 2;
    for (n, ch) in label.iter().enumerate() {
        let rows = glyph(*ch);
        for (row, bits) in rows.iter().enumerate() {
            for col in 0..3 {
                if bits & (0b100 >> col) == 0 { continue; }
                let x0 = left + (n * 4 + col) * scale;
                let y0 = top + row * scale;
                for y in y0..y0 + scale {
                    for x in x0..x0 + scale {
                        let i = (y * size + x) * 4;
                        rgba[i..i + 4].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
                    }
                }
            }
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(rgba: &[u8], x: usize, y: usize) -> [u8; 4] {
        let i = (y * OVERLAY_SIZE as usize + x) * 4;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    }

    #[test]
    fn labels_cap_at_nine_plus() {
        assert_eq!(overlay_label(1), "1");
        assert_eq!(overlay_label(9), "9");
        assert_eq!(overlay_label(10), "9+");
        assert_eq!(overlay_label(MAX_COUNT), "9+");
    }

    #[test]
    fn overlay_is_a_red_dot_with_a_white_count() {
        for count in [1, 7, 12] {
            let rgba = overlay_rgba(count);
            assert_eq!(rgba.len(), (OVERLAY_SIZE * OVERLAY_SIZE * 4) as usize);
            // Corners are transparent, the edge of the dot is red, and some pixels are white.
            assert_eq!(pixel(&rgba, 0, 0)[3], 0);
            assert_eq!(pixel(&rgba, 31, 31)[3], 0);
            assert_eq!(pixel(&rgba, 16, 2), [RED[0], RED[1], RED[2], 255]);
            let white = rgba.chunks(4).filter(|p| *p == [0xFF, 0xFF, 0xFF, 0xFF]).count();
            assert!(white > 0, "{count}");
        }
    }

    #[test]
    fn different_labels_draw_different_images() {
        assert_ne!(overlay_rgba(1), overlay_rgba(2));
        assert_eq!(overlay_rgba(10), overlay_rgba(250));
    }

    #[test]
    fn every_count_draws_without_panicking() {
        let len = (OVERLAY_SIZE * OVERLAY_SIZE * 4) as usize;
        for count in (0..=MAX_COUNT).chain([MAX_COUNT + 1, u32::MAX]) {
            assert_eq!(overlay_rgba(count).len(), len, "{count}");
        }
    }
}
