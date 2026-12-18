//! Pure text-chart helpers for the TUI (#157): smooth eighth-block meters and braille charts.
//!
//! Kept free of ratatui types (except in callers) so the glyph maths is unit-testable.

/// Partial-cell glyphs for 1/8 … 7/8 of a cell (left-aligned eighth blocks).
const EIGHTHS: [char; 7] = ['▏', '▎', '▍', '▌', '▋', '▊', '▉'];
/// Unfilled meter track (drawn dim by callers).
pub const TRACK: char = '·';

/// Split a `width`-cell meter at `pct` into `(filled, track)` strings with 1/8-cell precision.
/// `filled` is full blocks plus at most one partial block; both strings together are `width`
/// cells wide.
pub fn meter(pct: u8, width: usize) -> (String, String) {
    let eighths = (usize::from(pct.min(100)) * width * 8 + 50) / 100;
    let full = eighths / 8;
    let rem = eighths % 8;
    let mut filled = "█".repeat(full);
    let mut used = full;
    if rem > 0 && full < width {
        filled.push(EIGHTHS[rem - 1]);
        used += 1;
    }
    (filled, TRACK.to_string().repeat(width.saturating_sub(used)))
}

/// Braille dot bit for dot row `row` (0 = top) in the left (`col` 0) or right (`col` 1) column.
fn dot_bit(col: usize, row: usize) -> u32 {
    match (col, row) {
        (0, 0) => 0x01,
        (0, 1) => 0x02,
        (0, 2) => 0x04,
        (0, 3) => 0x40,
        (1, 0) => 0x08,
        (1, 1) => 0x10,
        (1, 2) => 0x20,
        _ => 0x80,
    }
}

/// Nearest-neighbour resample of `values` to `n` points.
fn resample(values: &[f64], n: usize) -> Vec<f64> {
    match values.len() {
        0 => vec![0.0; n],
        1 => vec![values[0]; n],
        len => (0..n)
            .map(|i| {
                let idx = if n <= 1 {
                    len - 1
                } else {
                    (i * (len - 1) + (n - 1) / 2) / (n - 1)
                };
                values[idx.min(len - 1)]
            })
            .collect(),
    }
}

/// One braille chart cell: its glyph and whether it holds any `area` (primary series) dots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrailleCell {
    pub ch: char,
    pub primary: bool,
}

/// Render a `width`×`height`-cell braille chart (2×4 dots per cell, top row first).
/// `area` is drawn as a filled area (e.g. burn-up done work); `line` as a single-dot line on top
/// (e.g. total scope). Both are scaled against `max` (clamped to at least 1).
pub fn braille_chart(
    area: &[f64],
    line: &[f64],
    max: f64,
    width: usize,
    height: usize,
) -> Vec<Vec<BrailleCell>> {
    let cols = width * 2;
    let dots_h = height * 4;
    let max = if max > 0.0 { max } else { 1.0 };
    let level = |v: f64| {
        let scaled = (v.max(0.0) / max * dots_h as f64).round() as usize;
        scaled.min(dots_h)
    };
    let area_lv: Vec<usize> = resample(area, cols).into_iter().map(level).collect();
    let line_lv: Vec<usize> = if line.is_empty() {
        Vec::new()
    } else {
        resample(line, cols).into_iter().map(level).collect()
    };
    let mut rows = Vec::with_capacity(height);
    for r in 0..height {
        let mut row = Vec::with_capacity(width);
        for c in 0..width {
            let mut bits = 0u32;
            let mut primary = false;
            for sub in 0..2 {
                let x = c * 2 + sub;
                for d in 0..4 {
                    // Dot height counted from the bottom of the chart (0-based).
                    let gy = (height - 1 - r) * 4 + (3 - d);
                    if gy < area_lv[x] {
                        bits |= dot_bit(sub, d);
                        primary = true;
                    }
                    if line_lv.get(x).is_some_and(|&lv| lv > 0 && gy == lv - 1) {
                        bits |= dot_bit(sub, d);
                    }
                }
            }
            let ch = char::from_u32(0x2800 + bits).unwrap_or(' ');
            row.push(BrailleCell { ch, primary });
        }
        rows.push(row);
    }
    rows
}

/// Braille spinner frames for loading, sending and waiting states (#161).
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// How long each spinner frame shows. The event loop already redraws every tick, so the
/// spinner needs no timer of its own: it is a pure function of the clock.
const SPINNER_FRAME_MS: i64 = 80;

/// The spinner frame to draw at `now_ms`.
pub fn spinner(now_ms: i64) -> &'static str {
    let frame = now_ms
        .div_euclid(SPINNER_FRAME_MS)
        .rem_euclid(SPINNER.len() as i64);
    SPINNER[usize::try_from(frame).unwrap_or(0)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(rows: &[Vec<BrailleCell>]) -> Vec<String> {
        rows.iter()
            .map(|r| r.iter().map(|c| c.ch).collect())
            .collect()
    }

    #[test]
    fn meter_uses_eighth_blocks_for_sub_cell_precision() {
        assert_eq!(meter(0, 4), (String::new(), "····".into()));
        assert_eq!(meter(100, 4), ("████".into(), String::new()));
        assert_eq!(meter(50, 4), ("██".into(), "··".into()));
        // 4 cells × 8 = 32 eighths; 10% → 3.2 → 3 eighths = one ▍ partial.
        assert_eq!(meter(10, 4), ("▍".into(), "···".into()));
        // 30% → 9.6 → 10 eighths = one full + ▎.
        assert_eq!(meter(30, 4), ("█▎".into(), "··".into()));
        let (f, t) = meter(73, 12);
        assert_eq!(f.chars().count() + t.chars().count(), 12);
    }

    #[test]
    fn braille_area_fills_from_the_bottom() {
        // Full-height column then empty column in a 1×1 cell.
        let rows = braille_chart(&[4.0, 0.0], &[], 4.0, 1, 1);
        assert_eq!(text(&rows), vec!["⡇".to_string()]);
        assert!(rows[0][0].primary);
        // Flat half-height area over a 2×1 chart: bottom two dot rows in every column.
        let rows = braille_chart(&[2.0], &[], 4.0, 2, 1);
        assert_eq!(text(&rows), vec!["⣤⣤".to_string()]);
        // Empty series renders blank braille, not spaces, and is not primary.
        let rows = braille_chart(&[0.0], &[], 4.0, 1, 2);
        assert_eq!(text(&rows), vec!["⠀".to_string(), "⠀".to_string()]);
        assert!(!rows[1][0].primary);
    }

    #[test]
    fn braille_line_draws_single_dot_at_value_and_rises() {
        // Scope line at the top of a 1-row chart with no area: top dots only.
        let rows = braille_chart(&[], &[4.0], 4.0, 1, 1);
        assert_eq!(text(&rows), vec!["⠉".to_string()]);
        assert!(!rows[0][0].primary);
        // Rising area across a 2-row chart: left half empty-ish, right full.
        let rows = braille_chart(&[0.0, 8.0], &[], 8.0, 1, 2);
        assert_eq!(text(&rows), vec!["⢸".to_string(), "⢸".to_string()]);
    }
}
