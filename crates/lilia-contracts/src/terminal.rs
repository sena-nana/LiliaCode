use serde::{Deserialize, Serialize};

pub const TERMINAL_GRID_CONTRACT_JSON: &str =
    include_str!("../contracts/terminal-grid-contract.json");

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum TerminalCellColor {
    #[default]
    Default,
    Indexed(u8),
    Rgb([u8; 3]),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalGridCell {
    pub text: String,
    pub width: u8,
    pub foreground: TerminalCellColor,
    pub background: TerminalCellColor,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalCursorShape {
    #[default]
    Block,
    Bar,
    Underline,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalGridPosition {
    pub row: u16,
    pub column: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalGridCursor {
    pub position: TerminalGridPosition,
    pub shape: TerminalCursorShape,
    pub visible: bool,
}

/// Full row-major terminal screen grid snapshot (`cells.len() == columns * rows`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalGridSnapshot {
    pub columns: u16,
    pub rows: u16,
    pub revision: u64,
    pub cells: Vec<TerminalGridCell>,
    #[serde(default)]
    pub dirty_rows: Vec<u16>,
    pub cursor: Option<TerminalGridCursor>,
    pub application_cursor: bool,
    pub bracketed_paste: bool,
    pub alternate_screen: bool,
}

impl TerminalGridSnapshot {
    pub fn blank(columns: u16, rows: u16) -> Self {
        let count = usize::from(columns) * usize::from(rows);
        Self {
            columns,
            rows,
            revision: 0,
            cells: vec![
                TerminalGridCell {
                    text: String::from(" "),
                    width: 1,
                    ..TerminalGridCell::default()
                };
                count
            ],
            dirty_rows: (0..rows).collect(),
            cursor: None,
            application_cursor: false,
            bracketed_paste: false,
            alternate_screen: false,
        }
    }

    pub fn row_cells(&self, row: u16) -> Option<&[TerminalGridCell]> {
        if row >= self.rows {
            return None;
        }
        let cols = usize::from(self.columns);
        let start = usize::from(row) * cols;
        let end = start + cols;
        self.cells.get(start..end)
    }
}

/// Incremental changed row payload for [`TerminalGridDelta`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalGridRowDelta {
    pub row: u16,
    pub cells: Vec<TerminalGridCell>,
}

/// Incremental terminal screen update between two revisions.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalGridDelta {
    pub columns: u16,
    pub rows: u16,
    pub revision: u64,
    pub full_reset: bool,
    pub changed_rows: Vec<TerminalGridRowDelta>,
    pub cursor: Option<TerminalGridCursor>,
    pub application_cursor: bool,
    pub bracketed_paste: bool,
    pub alternate_screen: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_grid_contract_json_parses_and_snapshot_is_row_major() {
        let contract: serde_json::Value =
            serde_json::from_str(TERMINAL_GRID_CONTRACT_JSON).expect("valid terminal contract");
        assert_eq!(contract["layout"], "row-major");

        let snap = TerminalGridSnapshot::blank(80, 24);
        assert_eq!(snap.cells.len(), 80 * 24);
        assert_eq!(snap.row_cells(0).map(<[TerminalGridCell]>::len), Some(80));
        assert_eq!(snap.row_cells(24), None);
    }
}
