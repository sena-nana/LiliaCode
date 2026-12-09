use super::*;

pub fn ansi_basic_color(index: u16, bright: bool, is_light: bool) -> [f32; 4] {
    let appearance = if is_light {
        ThemeAppearance::Light
    } else {
        ThemeAppearance::Dark
    };
    let slot = (index as usize & 0x7) + if bright { 8 } else { 0 };
    TerminalPalette::for_appearance(appearance).ansi16[slot]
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

fn resolve_terminal_color(color: TerminalCellColor, is_light: bool) -> Option<[f32; 4]> {
    match color {
        TerminalCellColor::Default => None,
        TerminalCellColor::Indexed(code) => Some(ansi_256_color(code, is_light)),
        TerminalCellColor::Rgb([r, g, b]) => Some([
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
            1.0,
        ]),
    }
}

pub fn grid_snapshot_to_terminal_screen(
    snapshot: &TerminalGridSnapshot,
    appearance: ThemeAppearance,
) -> TerminalScreen {
    let columns = snapshot.columns.max(1);
    let rows = snapshot.rows.max(1);
    let total = usize::from(columns) * usize::from(rows);
    let is_light = appearance == ThemeAppearance::Light;

    let mut cells: Vec<TerminalCell> = snapshot
        .cells
        .iter()
        .take(total)
        .map(|cell| {
            let cell_width = cell.width.min(2);
            TerminalCell {
                text: Arc::from(cell.text.as_str()),
                width: cell_width,
                foreground: resolve_terminal_color(cell.foreground, is_light),
                background: resolve_terminal_color(cell.background, is_light),
                bold: cell.bold,
                underline: cell.underline,
                dim: cell.dim,
                italic: cell.italic,
                inverse: cell.inverse,
            }
        })
        .collect();
    if cells.len() < total {
        cells.resize_with(total, TerminalCell::default);
    }

    let cursor = snapshot.cursor.map(|cur| TerminalCursor {
        position: TerminalPosition {
            row: cur.position.row.min(rows.saturating_sub(1)),
            column: cur.position.column.min(columns.saturating_sub(1)),
        },
        shape: match cur.shape {
            ContractCursorShape::Block => TerminalCursorShape::Block,
            ContractCursorShape::Bar => TerminalCursorShape::Bar,
            ContractCursorShape::Underline => TerminalCursorShape::Underline,
        },
        visible: cur.visible,
    });

    TerminalScreen {
        columns,
        rows,
        cells: cells.into(),
        cursor,
        application_cursor: snapshot.application_cursor,
        bracketed_paste: snapshot.bracketed_paste,
    }
}
