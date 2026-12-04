use std::sync::Arc;

use nana_ui::runtime::{
    TerminalCell, TerminalCursor, TerminalCursorShape, TerminalPosition, TerminalScreen,
};
use nana_ui::theme::ThemeAppearance;

const MAX_ANSI_PARSE_BYTES: usize = 32 * 1024;

#[derive(Clone, Copy, Debug, Default)]
struct CellStyle {
    fg: Option<[f32; 4]>,
    bg: Option<[f32; 4]>,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
}

fn tail_ansi_slice(raw: &str) -> &str {
    if raw.len() <= MAX_ANSI_PARSE_BYTES {
        return raw;
    }
    let mut start = raw.len() - MAX_ANSI_PARSE_BYTES;
    while start < raw.len() && !raw.is_char_boundary(start) {
        start += 1;
    }
    let candidate = &raw[start..];
    if let Some(nl) = candidate.find('\n') {
        &candidate[nl + 1..]
    } else {
        candidate
    }
}

/// Converts raw PTY scrollback text (including common ANSI/VT100 SGR, cursor,
/// erase, and OSC sequences) into a retained NanaUI [`TerminalScreen`] using
/// the default dark ANSI 16-color palette.
pub fn parse_ansi_to_terminal_screen(raw: &str, cols: u16, rows: u16) -> TerminalScreen {
    parse_ansi_to_terminal_screen_for_theme(raw, cols, rows, ThemeAppearance::Dark)
}

/// Converts raw PTY scrollback text into a retained NanaUI [`TerminalScreen`]
/// with an ANSI 16-color palette adapted to `appearance`.
pub fn parse_ansi_to_terminal_screen_for_theme(
    raw: &str,
    cols: u16,
    rows: u16,
    appearance: ThemeAppearance,
) -> TerminalScreen {
    let is_light = matches!(appearance, ThemeAppearance::Light);
    let cols = cols.clamp(20, 240);
    let rows = rows.clamp(6, 120);
    let cols_usize = usize::from(cols);
    let rows_usize = usize::from(rows);
    let raw = tail_ansi_slice(raw);

    let mut lines: Vec<Vec<TerminalCell>> = vec![vec![TerminalCell::default(); cols_usize]];
    let mut row: usize = 0;
    let mut col: usize = 0;
    let mut style = CellStyle::default();
    let mut cursor_visible = true;
    let mut saved_main_screen: Option<(Vec<Vec<TerminalCell>>, usize, usize)> = None;

    let bytes = raw.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            0x1b => {
                // ESC sequence
                i += 1;
                if i >= bytes.len() {
                    break;
                }
                match bytes[i] {
                    b'[' => {
                        // CSI sequence: ESC [ <params> <final>
                        i += 1;
                        let start = i;
                        while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                            i += 1;
                        }
                        if i < bytes.len() {
                            let params = std::str::from_utf8(&bytes[start..i]).unwrap_or("");
                            let final_byte = bytes[i];
                            i += 1;
                            apply_csi(
                                params,
                                final_byte,
                                cols_usize,
                                rows_usize,
                                is_light,
                                &mut lines,
                                &mut row,
                                &mut col,
                                &mut style,
                                &mut cursor_visible,
                                &mut saved_main_screen,
                            );
                        }
                    }
                    b']' => {
                        // OSC sequence: ESC ] ... (BEL or ST)
                        i += 1;
                        while i < bytes.len() {
                            if bytes[i] == 0x07 {
                                i += 1;
                                break;
                            }
                            if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                                i += 2;
                                break;
                            }
                            i += 1;
                        }
                    }
                    b'(' | b')' | b'*' | b'+' => {
                        i = (i + 2).min(bytes.len());
                    }
                    _ => {
                        i += 1;
                    }
                }
            }
            b'\r' => {
                col = 0;
                i += 1;
            }
            b'\n' => {
                row += 1;
                col = 0;
                ensure_row(&mut lines, &mut row, cols_usize);
                i += 1;
            }
            0x08 => {
                col = col.saturating_sub(1);
                i += 1;
            }
            b'\t' => {
                let next_tab = ((col / 8) + 1) * 8;
                let target = next_tab.min(cols_usize.saturating_sub(1));
                ensure_row(&mut lines, &mut row, cols_usize);
                while col < target {
                    lines[row][col] = make_cell(" ", style);
                    col += 1;
                }
                i += 1;
            }
            0x00..=0x1f => {
                i += 1;
            }
            _ => {
                // Decode UTF-8 scalar
                let slice = &raw[i..];
                if let Some(ch) = slice.chars().next() {
                    i += ch.len_utf8();
                    let char_width = if is_wide_char(ch) { 2 } else { 1 };
                    if col + char_width > cols_usize {
                        row += 1;
                        col = 0;
                    }
                    ensure_row(&mut lines, &mut row, cols_usize);
                    let mut buf = [0u8; 4];
                    let text = ch.encode_utf8(&mut buf);
                    let mut cell = make_cell(text, style);
                    cell.width = char_width as u8;
                    lines[row][col] = cell;
                    if char_width == 2 && col + 1 < cols_usize {
                        let mut cont = make_cell("", style);
                        cont.width = 0;
                        lines[row][col + 1] = cont;
                    }
                    col += char_width;
                } else {
                    i += 1;
                }
            }
        }
    }

    let total_lines = lines.len();
    let start_line = total_lines.saturating_sub(rows_usize);
    let mut cells = Vec::with_capacity(cols_usize * rows_usize);
    for screen_r in 0..rows_usize {
        if let Some(line) = lines.get(start_line + screen_r) {
            cells.extend(line.iter().cloned());
        } else {
            cells.extend(std::iter::repeat_n(TerminalCell::default(), cols_usize));
        }
    }

    let cursor_row = row
        .saturating_sub(start_line)
        .min(rows_usize.saturating_sub(1)) as u16;
    let cursor_col = col.min(cols_usize.saturating_sub(1)) as u16;

    TerminalScreen {
        columns: cols,
        rows,
        cells: Arc::from(cells),
        cursor: Some(TerminalCursor {
            position: TerminalPosition {
                row: cursor_row,
                column: cursor_col,
            },
            shape: TerminalCursorShape::Bar,
            visible: cursor_visible,
        }),
        application_cursor: false,
        bracketed_paste: false,
    }
}

fn ensure_row(lines: &mut Vec<Vec<TerminalCell>>, row: &mut usize, cols: usize) {
    while lines.len() <= *row {
        lines.push(vec![TerminalCell::default(); cols]);
    }
    // Cap in-memory virtual scrollback to 400 rows to stay bounded.
    if lines.len() > 400 {
        let excess = lines.len() - 400;
        lines.drain(0..excess);
        *row = row.saturating_sub(excess);
    }
    if !lines.is_empty() {
        *row = (*row).min(lines.len() - 1);
    }
}

fn make_cell(text: &str, style: CellStyle) -> TerminalCell {
    TerminalCell {
        text: Arc::from(text),
        width: 1,
        foreground: style.fg,
        background: style.bg,
        bold: style.bold,
        underline: style.underline,
        dim: style.dim,
        italic: style.italic,
        inverse: style.inverse,
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_csi(
    params: &str,
    final_byte: u8,
    cols: usize,
    rows: usize,
    is_light: bool,
    lines: &mut Vec<Vec<TerminalCell>>,
    row: &mut usize,
    col: &mut usize,
    style: &mut CellStyle,
    cursor_visible: &mut bool,
    saved_main_screen: &mut Option<(Vec<Vec<TerminalCell>>, usize, usize)>,
) {
    let is_private = params.starts_with('?');
    let clean = params.trim_start_matches(['?', '>', '!']);
    let nums: Vec<u16> = if clean.is_empty() {
        Vec::new()
    } else {
        clean
            .split(';')
            .map(|part| part.parse::<u16>().unwrap_or(0))
            .collect()
    };

    match final_byte {
        b'm' => {
            if nums.is_empty() {
                *style = CellStyle::default();
                return;
            }
            let mut idx = 0;
            while idx < nums.len() {
                match nums[idx] {
                    0 => *style = CellStyle::default(),
                    1 => style.bold = true,
                    2 => style.dim = true,
                    3 => style.italic = true,
                    4 => style.underline = true,
                    7 => style.inverse = true,
                    22 => {
                        style.bold = false;
                        style.dim = false;
                    }
                    23 => style.italic = false,
                    24 => style.underline = false,
                    27 => style.inverse = false,
                    30..=37 => style.fg = Some(ansi_basic_color(nums[idx] - 30, false, is_light)),
                    39 => style.fg = None,
                    40..=47 => style.bg = Some(ansi_basic_color(nums[idx] - 40, false, is_light)),
                    49 => style.bg = None,
                    90..=97 => style.fg = Some(ansi_basic_color(nums[idx] - 90, true, is_light)),
                    100..=107 => {
                        style.bg = Some(ansi_basic_color(nums[idx] - 100, true, is_light))
                    }
                    38 | 48 => {
                        let is_fg = nums[idx] == 38;
                        if nums.get(idx + 1) == Some(&2) && idx + 4 < nums.len() {
                            let color = [
                                f32::from(nums[idx + 2].min(255)) / 255.0,
                                f32::from(nums[idx + 3].min(255)) / 255.0,
                                f32::from(nums[idx + 4].min(255)) / 255.0,
                                1.0,
                            ];
                            if is_fg {
                                style.fg = Some(color);
                            } else {
                                style.bg = Some(color);
                            }
                            idx += 4;
                        } else if nums.get(idx + 1) == Some(&5) && idx + 2 < nums.len() {
                            let color = ansi_256_color(nums[idx + 2] as u8, is_light);
                            if is_fg {
                                style.fg = Some(color);
                            } else {
                                style.bg = Some(color);
                            }
                            idx += 2;
                        }
                    }
                    _ => {}
                }
                idx += 1;
            }
        }
        b'J' => {
            let mode = nums.first().copied().unwrap_or(0);
            match mode {
                0 => {
                    ensure_row(lines, row, cols);
                    for cell in lines[*row].iter_mut().skip((*col).min(cols)) {
                        *cell = TerminalCell::default();
                    }
                    for line in lines.iter_mut().skip(*row + 1) {
                        for cell in line.iter_mut() {
                            *cell = TerminalCell::default();
                        }
                    }
                }
                1 => {
                    ensure_row(lines, row, cols);
                    let base = lines.len().saturating_sub(rows);
                    for line in lines.iter_mut().take(*row).skip(base) {
                        for cell in line.iter_mut() {
                            *cell = TerminalCell::default();
                        }
                    }
                    for cell in lines[*row].iter_mut().take((*col + 1).min(cols)) {
                        *cell = TerminalCell::default();
                    }
                }
                2 | 3 => {
                    lines.clear();
                    lines.push(vec![TerminalCell::default(); cols]);
                    *row = 0;
                    *col = 0;
                }
                _ => {}
            }
        }
        b'K' => {
            let mode = nums.first().copied().unwrap_or(0);
            ensure_row(lines, row, cols);
            let line = &mut lines[*row];
            match mode {
                0 => {
                    for cell in line.iter_mut().skip((*col).min(cols)) {
                        *cell = TerminalCell::default();
                    }
                }
                1 => {
                    for cell in line.iter_mut().take((*col + 1).min(cols)) {
                        *cell = TerminalCell::default();
                    }
                }
                2 => {
                    for cell in line.iter_mut() {
                        *cell = TerminalCell::default();
                    }
                }
                _ => {}
            }
        }
        b'H' | b'f' => {
            let base = lines.len().saturating_sub(rows);
            let target_r = usize::from(nums.first().copied().unwrap_or(1).saturating_sub(1));
            let target_c = usize::from(nums.get(1).copied().unwrap_or(1).saturating_sub(1));
            *row = base + target_r.min(rows.saturating_sub(1));
            *col = target_c.min(cols.saturating_sub(1));
            ensure_row(lines, row, cols);
        }
        b'A' => {
            let n = usize::from(nums.first().copied().unwrap_or(1).max(1));
            *row = row.saturating_sub(n);
        }
        b'B' => {
            let n = usize::from(nums.first().copied().unwrap_or(1).max(1));
            *row = (*row + n).min(lines.len().saturating_add(rows));
            ensure_row(lines, row, cols);
        }
        b'C' => {
            let n = usize::from(nums.first().copied().unwrap_or(1).max(1));
            *col = (*col + n).min(cols.saturating_sub(1));
        }
        b'D' => {
            let n = usize::from(nums.first().copied().unwrap_or(1).max(1));
            *col = col.saturating_sub(n);
        }
        b'G' => {
            let target = usize::from(nums.first().copied().unwrap_or(1).saturating_sub(1));
            *col = target.min(cols.saturating_sub(1));
        }
        b'h' | b'l' if is_private => {
            let enable = final_byte == b'h';
            for &mode in &nums {
                match mode {
                    1049 | 47 | 1047 => {
                        if enable {
                            if saved_main_screen.is_none() {
                                *saved_main_screen = Some((std::mem::take(lines), *row, *col));
                            }
                            *lines = vec![vec![TerminalCell::default(); cols]];
                            *row = 0;
                            *col = 0;
                        } else if let Some((main_lines, main_row, main_col)) =
                            saved_main_screen.take()
                        {
                            *lines = main_lines;
                            *row = main_row;
                            *col = main_col;
                            ensure_row(lines, row, cols);
                        } else {
                            lines.clear();
                            lines.push(vec![TerminalCell::default(); cols]);
                            *row = 0;
                            *col = 0;
                        }
                    }
                    25 => *cursor_visible = enable,
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// Returns the theme-adapted ANSI 16-color palette entry (`index` 0..=7,
/// `bright` for SGR 90..=97 / 100..=107). Light colors target readable
/// contrast against `SemanticColorRole::Surface` (~#F3F4F6).
pub fn ansi_basic_color(index: u16, bright: bool, is_light: bool) -> [f32; 4] {
    if is_light {
        return match (index, bright) {
            (0, false) => [0.10, 0.11, 0.14, 1.0],
            (1, false) => [0.76, 0.16, 0.14, 1.0],
            (2, false) => [0.08, 0.46, 0.22, 1.0],
            (3, false) => [0.56, 0.36, 0.02, 1.0],
            (4, false) => [0.05, 0.39, 0.78, 1.0],
            (5, false) => [0.54, 0.19, 0.68, 1.0],
            (6, false) => [0.04, 0.44, 0.54, 1.0],
            (7, false) => [0.32, 0.35, 0.41, 1.0],
            (0, true) => [0.38, 0.42, 0.48, 1.0],
            (1, true) => [0.69, 0.12, 0.12, 1.0],
            (2, true) => [0.06, 0.40, 0.18, 1.0],
            (3, true) => [0.48, 0.30, 0.00, 1.0],
            (4, true) => [0.03, 0.31, 0.67, 1.0],
            (5, true) => [0.44, 0.15, 0.58, 1.0],
            (6, true) => [0.02, 0.36, 0.46, 1.0],
            _ => [0.12, 0.14, 0.18, 1.0],
        };
    }
    match (index, bright) {
        (0, false) => [0.15, 0.16, 0.19, 1.0],
        (1, false) => [0.88, 0.35, 0.35, 1.0],
        (2, false) => [0.34, 0.78, 0.48, 1.0],
        (3, false) => [0.89, 0.72, 0.30, 1.0],
        (4, false) => [0.35, 0.62, 0.94, 1.0],
        (5, false) => [0.76, 0.46, 0.88, 1.0],
        (6, false) => [0.30, 0.78, 0.82, 1.0],
        (7, false) => [0.84, 0.86, 0.90, 1.0],
        (0, true) => [0.46, 0.49, 0.54, 1.0],
        (1, true) => [0.96, 0.48, 0.48, 1.0],
        (2, true) => [0.48, 0.88, 0.59, 1.0],
        (3, true) => [0.96, 0.84, 0.44, 1.0],
        (4, true) => [0.52, 0.75, 0.98, 1.0],
        (5, true) => [0.87, 0.62, 0.96, 1.0],
        (6, true) => [0.48, 0.89, 0.92, 1.0],
        _ => [0.97, 0.98, 0.99, 1.0],
    }
}

fn ansi_256_color(code: u8, is_light: bool) -> [f32; 4] {
    match code {
        0..=7 => ansi_basic_color(u16::from(code), false, is_light),
        8..=15 => ansi_basic_color(u16::from(code - 8), true, is_light),
        16..=231 => {
            let v = code - 16;
            let r = v / 36;
            let g = (v % 36) / 6;
            let b = v % 6;
            let scale = |c: u8| {
                if c == 0 {
                    0.0
                } else {
                    (55.0 + f32::from(c) * 40.0) / 255.0
                }
            };
            [scale(r), scale(g), scale(b), 1.0]
        }
        232..=255 => {
            let gray = (8.0 + f32::from(code - 232) * 10.0) / 255.0;
            [gray, gray, gray, 1.0]
        }
    }
}

fn is_wide_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
    )
}

#[cfg(test)]
mod tests {
    use nana_ui::theme::ThemeAppearance;

    use super::{
        ansi_basic_color, parse_ansi_to_terminal_screen, parse_ansi_to_terminal_screen_for_theme,
    };

    fn relative_luminance(rgb: [f32; 4]) -> f32 {
        let linear = |c: f32| {
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(rgb[0]) + 0.7152 * linear(rgb[1]) + 0.0722 * linear(rgb[2])
    }

    fn contrast_ratio(a: [f32; 4], b: [f32; 4]) -> f32 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn screen_row_text(screen: &nana_ui::runtime::TerminalScreen, row: u16) -> String {
        let cols = usize::from(screen.columns);
        let start = usize::from(row) * cols;
        let end = start + cols;
        screen.cells[start..end]
            .iter()
            .map(|cell| {
                if cell.text.is_empty() {
                    " "
                } else {
                    cell.text.as_ref()
                }
            })
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    #[test]
    fn parse_ansi_handles_over_400_lines_tabs_sgr_and_erase_without_panicking() {
        let mut raw = String::new();
        for idx in 1..=520 {
            raw.push_str(&format!("\x1b[32mline-{idx:03}\x1b[0m\tcol2\x1b[K\r\n"));
        }
        raw.push_str("\x1b[36mFINAL_TAIL_MARKER\x1b[0m   \x1b[5D\x1b[K");

        let screen = parse_ansi_to_terminal_screen(&raw, 80, 24);
        assert_eq!(screen.columns, 80);
        assert_eq!(screen.rows, 24);
        assert_eq!(screen.cells.len(), 80 * 24);

        let cursor = screen.cursor.expect("visible cursor");
        assert!(cursor.position.row < 24);
        assert!(cursor.position.column < 80);

        let rendered: Vec<String> = (0..24).map(|r| screen_row_text(&screen, r)).collect();
        assert!(
            rendered
                .iter()
                .any(|line| line.contains("line-520") && line.contains("col2")),
            "expected tail scrollback line-520 with tab-aligned col2 in rendered viewport: {rendered:?}"
        );
        assert!(
            rendered.iter().any(|line| line.contains("FINAL_TAIL_MARK")),
            "expected final tail marker in rendered viewport: {rendered:?}"
        );
        // Verify ANSI SGR foreground color was preserved on the final line
        let final_row_idx = rendered
            .iter()
            .position(|line| line.contains("FINAL_TAIL_MARK"))
            .expect("final row index");
        let first_cell = &screen.cells[final_row_idx * 80];
        assert!(
            first_cell.foreground.is_some(),
            "expected cyan SGR foreground color on final tail cell"
        );
    }

    #[test]
    fn parse_ansi_bounds_tail_and_handles_alt_screen_and_cursor_visibility() {
        let huge_prefix = format!("{}\n", "X".repeat(40_000));
        let raw_alt = format!("{huge_prefix}MAIN_LINE\r\n\x1b[?1049hALT_CONTENT\x1b[?25l");
        let alt_screen = parse_ansi_to_terminal_screen(&raw_alt, 80, 24);
        assert!(
            !alt_screen.cursor.expect("cursor").visible,
            "CSI ?25l must hide cursor"
        );
        let alt_text: Vec<String> = (0..24).map(|r| screen_row_text(&alt_screen, r)).collect();
        assert!(
            alt_text.iter().any(|l| l.contains("ALT_CONTENT")),
            "expected alt-screen content: {alt_text:?}"
        );
        assert!(
            !alt_text.iter().any(|l| l.contains("MAIN_LINE")),
            "alt-screen should isolate from main buffer: {alt_text:?}"
        );

        let raw_restored = format!("{raw_alt}\x1b[?1049l\x1b[?25hAFTER_MAIN");
        let restored = parse_ansi_to_terminal_screen(&raw_restored, 80, 24);
        assert!(
            restored.cursor.expect("cursor").visible,
            "CSI ?25h must show cursor"
        );
        let restored_text: Vec<String> = (0..24).map(|r| screen_row_text(&restored, r)).collect();
        assert!(
            restored_text.iter().any(|l| l.contains("MAIN_LINE"))
                && restored_text.iter().any(|l| l.contains("AFTER_MAIN")),
            "expected restored main screen plus trailing output: {restored_text:?}"
        );
    }

    #[test]
    fn ansi_16_palette_adapts_for_light_and_dark_themes_with_readable_contrast() {
        let light_surface = [243.0 / 255.0, 244.0 / 255.0, 246.0 / 255.0, 1.0];
        for bright in [false, true] {
            for idx in 0..8_u16 {
                let light_fg = ansi_basic_color(idx, bright, true);
                let dark_fg = ansi_basic_color(idx, bright, false);
                let ratio = contrast_ratio(light_fg, light_surface);
                assert!(
                    ratio >= 4.5,
                    "Light ANSI ({idx}, bright={bright}) contrast {ratio:.2}:1 must be >= 4.5:1 on light surface"
                );
                assert_ne!(
                    light_fg, dark_fg,
                    "Light and Dark ANSI ({idx}, bright={bright}) palettes should differ"
                );
            }
        }

        let light_screen = parse_ansi_to_terminal_screen_for_theme(
            "\x1b[37mwhite\x1b[0m \x1b[93myellow\x1b[0m",
            80,
            24,
            ThemeAppearance::Light,
        );
        let dark_screen = parse_ansi_to_terminal_screen_for_theme(
            "\x1b[37mwhite\x1b[0m \x1b[93myellow\x1b[0m",
            80,
            24,
            ThemeAppearance::Dark,
        );
        assert_eq!(
            light_screen.cells[0].foreground,
            Some(ansi_basic_color(7, false, true))
        );
        assert_eq!(
            dark_screen.cells[0].foreground,
            Some(ansi_basic_color(7, false, false))
        );
        assert_eq!(
            light_screen.cells[6].foreground,
            Some(ansi_basic_color(3, true, true))
        );
        assert_eq!(
            dark_screen.cells[6].foreground,
            Some(ansi_basic_color(3, true, false))
        );
    }
}
