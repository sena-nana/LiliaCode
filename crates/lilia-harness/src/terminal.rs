use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use lilia_contracts::{
    TerminalCellColor, TerminalCursorShape, TerminalGridCell, TerminalGridCursor,
    TerminalGridDelta, TerminalGridPosition, TerminalGridRowDelta, TerminalGridSnapshot,
};
use lilia_plugin_terminal::{PtyEvent, PtySessionInfo, PtySessionManager, TerminalError};

pub const DEFAULT_TERMINAL_SCROLLBACK_ROWS: usize = 5000;
const MAX_ONE_SHOT_ANSI_BYTES: usize = 64 * 1024;

/// Clamps terminal dimensions to safe UI/PTY bounds (`cols: 20..=240`, `rows: 6..=120`).
pub fn clamp_terminal_dimensions(cols: u16, rows: u16) -> (u16, u16) {
    (cols.clamp(20, 240), rows.clamp(6, 120))
}

/// Event emitted when a live PTY session produces new output, resizes, or exits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalWakeupEvent {
    pub session_id: String,
    pub revision: u64,
    pub exited: bool,
    pub exit_code: Option<i32>,
}

/// Callback hook for event-driven host notifications (e.g. desktop UI message dispatch).
pub type TerminalWakeupSink = Arc<dyn Fn(TerminalWakeupEvent) + Send + Sync>;

/// Subscription receiving event-driven [`TerminalWakeupEvent`] notifications without polling.
#[derive(Debug)]
pub struct TerminalWakeupSubscription {
    rx: mpsc::Receiver<TerminalWakeupEvent>,
}

impl TerminalWakeupSubscription {
    pub fn recv(&self) -> Result<TerminalWakeupEvent, mpsc::RecvError> {
        self.rx.recv()
    }

    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<TerminalWakeupEvent, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }

    pub fn try_recv(&self) -> Result<TerminalWakeupEvent, mpsc::TryRecvError> {
        self.rx.try_recv()
    }
}

/// Stateful VT100/xterm terminal emulator backed by `vt100::Parser`, emitting
/// row-major [`TerminalGridSnapshot`] and incremental [`TerminalGridDelta`] updates.
pub struct TerminalEmulator {
    parser: vt100::Parser,
    revision: u64,
    last_sent_cells: Vec<TerminalGridCell>,
    last_sent_cols: u16,
    last_sent_rows: u16,
    last_sent_alt: bool,
}

impl std::fmt::Debug for TerminalEmulator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (rows, cols) = self.parser.screen().size();
        f.debug_struct("TerminalEmulator")
            .field("rows", &rows.get())
            .field("cols", &cols.get())
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

impl TerminalEmulator {
    pub fn new(cols: u16, rows: u16, scrollback_rows: usize) -> Self {
        let cols_nz = NonZeroU16::new(cols.clamp(1, 240)).expect("non-zero cols");
        let rows_nz = NonZeroU16::new(rows.clamp(1, 120)).expect("non-zero rows");
        Self {
            parser: vt100::Parser::new(rows_nz, cols_nz, scrollback_rows),
            revision: 0,
            last_sent_cells: Vec::new(),
            last_sent_cols: 0,
            last_sent_rows: 0,
            last_sent_alt: false,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn size(&self) -> (u16, u16) {
        let (rows, cols) = self.parser.screen().size();
        (cols.get(), rows.get())
    }

    pub fn process(&mut self, bytes: &[u8]) -> u64 {
        if !bytes.is_empty() {
            self.parser.process(bytes);
            self.revision = self.revision.saturating_add(1);
        }
        self.revision
    }

    pub fn resize(&mut self, cols: u16, rows: u16) -> u64 {
        let cols_nz = NonZeroU16::new(cols.clamp(1, 240)).expect("non-zero cols");
        let rows_nz = NonZeroU16::new(rows.clamp(1, 120)).expect("non-zero rows");
        let (cur_rows, cur_cols) = self.parser.screen().size();
        if cur_cols != cols_nz || cur_rows != rows_nz {
            self.parser.set_size(rows_nz, cols_nz);
            self.revision = self.revision.saturating_add(1);
        }
        self.revision
    }

    pub fn set_scrollback(&mut self, offset: usize) -> u64 {
        self.set_scrollback_checked(offset).0
    }

    pub fn set_scrollback_checked(&mut self, offset: usize) -> (u64, bool) {
        let prev = self.parser.screen().scrollback();
        self.parser.screen_mut().set_scrollback(offset);
        let actual = self.parser.screen().scrollback();
        if actual != prev {
            self.revision = self.revision.saturating_add(1);
            (self.revision, true)
        } else {
            (self.revision, false)
        }
    }

    pub fn scrollback_len(&self) -> usize {
        self.parser.screen().scrollback_len()
    }

    pub fn scrollback(&self) -> usize {
        self.parser.screen().scrollback()
    }

    pub fn snapshot(&self) -> TerminalGridSnapshot {
        let screen = self.parser.screen();
        let (rows_nz, cols_nz) = screen.size();
        let cols = cols_nz.get();
        let rows = rows_nz.get();
        let cells = extract_grid_cells(screen, cols, rows);
        TerminalGridSnapshot {
            columns: cols,
            rows,
            revision: self.revision,
            cells,
            dirty_rows: (0..rows).collect(),
            cursor: Some(extract_cursor(screen, cols, rows)),
            application_cursor: screen.application_cursor(),
            bracketed_paste: screen.bracketed_paste(),
            alternate_screen: screen.alternate_screen(),
        }
    }

    /// Computes an incremental row-level delta against the previously emitted frame
    /// and advances the internal baseline.
    pub fn take_delta(&mut self) -> TerminalGridDelta {
        let screen = self.parser.screen();
        let (rows_nz, cols_nz) = screen.size();
        let cols = cols_nz.get();
        let rows = rows_nz.get();
        let cells = extract_grid_cells(screen, cols, rows);
        let alt = screen.alternate_screen();
        let full_reset = self.last_sent_cells.is_empty()
            || self.last_sent_cols != cols
            || self.last_sent_rows != rows
            || self.last_sent_alt != alt;

        let cols_usize = usize::from(cols);
        let mut changed_rows = Vec::new();
        for r in 0..rows {
            let start = usize::from(r) * cols_usize;
            let end = start + cols_usize;
            let row_slice = &cells[start..end];
            if full_reset || self.last_sent_cells.get(start..end) != Some(row_slice) {
                changed_rows.push(TerminalGridRowDelta {
                    row: r,
                    cells: row_slice.to_vec(),
                });
            }
        }

        let delta = TerminalGridDelta {
            columns: cols,
            rows,
            revision: self.revision,
            full_reset,
            changed_rows,
            cursor: Some(extract_cursor(screen, cols, rows)),
            application_cursor: screen.application_cursor(),
            bracketed_paste: screen.bracketed_paste(),
            alternate_screen: alt,
        };

        self.last_sent_cells = cells;
        self.last_sent_cols = cols;
        self.last_sent_rows = rows;
        self.last_sent_alt = alt;
        delta
    }
}

/// One-shot ANSI/VT100 byte stream parser producing a [`TerminalGridSnapshot`].
pub fn parse_ansi_to_grid_snapshot(raw: &[u8], cols: u16, rows: u16) -> TerminalGridSnapshot {
    let (cols, rows) = clamp_terminal_dimensions(cols, rows);
    let slice = tail_ansi_bytes(raw, MAX_ONE_SHOT_ANSI_BYTES);
    let mut emu = TerminalEmulator::new(cols, rows, DEFAULT_TERMINAL_SCROLLBACK_ROWS);
    emu.process(slice);
    emu.snapshot()
}

fn tail_ansi_bytes(raw: &[u8], max_bytes: usize) -> &[u8] {
    if raw.len() <= max_bytes {
        return raw;
    }
    let start = raw.len() - max_bytes;
    let candidate = &raw[start..];
    if let Some(nl_pos) = candidate.iter().position(|&b| b == b'\n') {
        &candidate[nl_pos + 1..]
    } else {
        candidate
    }
}

fn map_vt100_color(color: vt100::Color) -> TerminalCellColor {
    match color {
        vt100::Color::Default => TerminalCellColor::Default,
        vt100::Color::Idx(idx) => TerminalCellColor::Indexed(idx),
        vt100::Color::Rgb(r, g, b) => TerminalCellColor::Rgb([r, g, b]),
    }
}

fn map_cursor_shape(style: vt100::CursorStyle) -> TerminalCursorShape {
    match style {
        vt100::CursorStyle::Default
        | vt100::CursorStyle::BlinkVerticalBar
        | vt100::CursorStyle::SteadyVerticalBar => TerminalCursorShape::Bar,
        vt100::CursorStyle::BlinkBlock | vt100::CursorStyle::SteadyBlock => {
            TerminalCursorShape::Block
        }
        vt100::CursorStyle::BlinkUnderline | vt100::CursorStyle::SteadyUnderline => {
            TerminalCursorShape::Underline
        }
    }
}

fn extract_cursor(screen: &vt100::Screen, cols: u16, rows: u16) -> TerminalGridCursor {
    let (cur_row, cur_col) = screen.cursor_position();
    TerminalGridCursor {
        position: TerminalGridPosition {
            row: cur_row.min(rows.saturating_sub(1)),
            column: cur_col.min(cols.saturating_sub(1)),
        },
        shape: map_cursor_shape(screen.cursor_style()),
        visible: !screen.hide_cursor(),
    }
}

fn extract_grid_cells(screen: &vt100::Screen, cols: u16, rows: u16) -> Vec<TerminalGridCell> {
    let mut cells = Vec::with_capacity(usize::from(cols) * usize::from(rows));
    for r in 0..rows {
        for c in 0..cols {
            let Some(cell) = screen.cell(r, c) else {
                cells.push(TerminalGridCell {
                    text: String::from(" "),
                    width: 1,
                    ..TerminalGridCell::default()
                });
                continue;
            };
            if cell.is_wide_continuation() {
                cells.push(TerminalGridCell {
                    text: String::new(),
                    width: 0,
                    foreground: map_vt100_color(cell.fgcolor()),
                    background: map_vt100_color(cell.bgcolor()),
                    bold: cell.bold(),
                    dim: cell.dim(),
                    italic: cell.italic(),
                    underline: cell.underline(),
                    inverse: cell.inverse(),
                });
            } else {
                let text = if cell.has_contents() {
                    cell.contents().to_owned()
                } else {
                    String::from(" ")
                };
                cells.push(TerminalGridCell {
                    text,
                    width: if cell.is_wide() { 2 } else { 1 },
                    foreground: map_vt100_color(cell.fgcolor()),
                    background: map_vt100_color(cell.bgcolor()),
                    bold: cell.bold(),
                    dim: cell.dim(),
                    italic: cell.italic(),
                    underline: cell.underline(),
                    inverse: cell.inverse(),
                });
            }
        }
    }
    cells
}

/// Backend terminal coordinator owning PTY lifecycle, stateful `vt100` screen emulation,
/// and event-driven output wakeup delivery without per-tab polling timers.
pub struct LiliaPtyTerminalService {
    pty: Arc<PtySessionManager>,
    emulators: Arc<Mutex<BTreeMap<String, Arc<Mutex<TerminalEmulator>>>>>,
    wakeup_subscribers: Arc<Mutex<Vec<mpsc::Sender<TerminalWakeupEvent>>>>,
    wakeup_sink: Arc<Mutex<Option<TerminalWakeupSink>>>,
}

impl std::fmt::Debug for LiliaPtyTerminalService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiliaPtyTerminalService")
            .field("pty", &self.pty)
            .finish_non_exhaustive()
    }
}

impl LiliaPtyTerminalService {
    pub fn new(pty: Arc<PtySessionManager>) -> Self {
        Self {
            pty,
            emulators: Arc::new(Mutex::new(BTreeMap::new())),
            wakeup_subscribers: Arc::new(Mutex::new(Vec::new())),
            wakeup_sink: Arc::new(Mutex::new(None)),
        }
    }

    pub fn pty_manager(&self) -> Arc<PtySessionManager> {
        Arc::clone(&self.pty)
    }

    /// Registers an optional synchronous wakeup sink invoked whenever a PTY session updates or exits.
    pub fn set_wakeup_sink(&self, sink: Option<TerminalWakeupSink>) {
        if let Ok(mut guard) = self.wakeup_sink.lock() {
            *guard = sink;
        }
    }

    /// Subscribes to event-driven PTY terminal wakeup signals.
    pub fn subscribe_wakeups(&self) -> TerminalWakeupSubscription {
        let (tx, rx) = mpsc::channel();
        if let Ok(mut guard) = self.wakeup_subscribers.lock() {
            guard.push(tx);
        }
        TerminalWakeupSubscription { rx }
    }

    pub fn spawn_session(
        &self,
        cwd: &Path,
        shell: Option<&str>,
        cols: u16,
        rows: u16,
    ) -> Result<PtySessionInfo, TerminalError> {
        let (cols, rows) = clamp_terminal_dimensions(cols, rows);
        let info = self.pty.spawn_session(cwd, shell, cols, rows)?;
        let sid = info.session_id.clone();

        let emulator = Arc::new(Mutex::new(TerminalEmulator::new(
            cols,
            rows,
            DEFAULT_TERMINAL_SCROLLBACK_ROWS,
        )));
        if let Ok(mut guard) = self.emulators.lock() {
            guard.insert(sid.clone(), Arc::clone(&emulator));
        }

        let sub = self.pty.subscribe_output(&sid)?;
        let subscribers = Arc::clone(&self.wakeup_subscribers);
        let sink_ref = Arc::clone(&self.wakeup_sink);

        std::thread::Builder::new()
            .name(format!("lilia-vt100-feed-{sid}"))
            .spawn(move || {
                let mut wakeup = TerminalWakeupEvent {
                    session_id: sid,
                    revision: 0,
                    exited: false,
                    exit_code: None,
                };
                // Blocking receive wakes immediately on PTY output or channel disconnect (no polling).
                while let Ok(event) = sub.recv() {
                    match event {
                        PtyEvent::Output(chunk) => {
                            if let Ok(mut emu) = emulator.lock() {
                                wakeup.revision = emu.process(&chunk.data);
                            }
                        }
                        PtyEvent::Ended { exit_code } => {
                            wakeup.exited = true;
                            wakeup.exit_code = exit_code;
                        }
                    }
                    emit_wakeup(&subscribers, &sink_ref, wakeup.clone());
                }
            })
            .map_err(TerminalError::Io)?;

        Ok(info)
    }

    pub fn write_input(&self, session_id: &str, data: &[u8]) -> Result<(), TerminalError> {
        self.pty.write_input(session_id, data)
    }

    pub fn resize(&self, session_id: &str, cols: u16, rows: u16) -> Result<(), TerminalError> {
        let (cols, rows) = clamp_terminal_dimensions(cols, rows);
        self.pty.resize(session_id, cols, rows)?;
        if let Ok(guard) = self.emulators.lock()
            && let Some(emu) = guard.get(session_id).cloned()
            && let Ok(mut emu_guard) = emu.lock()
        {
            let rev = emu_guard.resize(cols, rows);
            drop(emu_guard);
            emit_wakeup(
                &self.wakeup_subscribers,
                &self.wakeup_sink,
                TerminalWakeupEvent {
                    session_id: session_id.to_owned(),
                    revision: rev,
                    exited: false,
                    exit_code: None,
                },
            );
        }
        Ok(())
    }

    pub fn screen_snapshot(&self, session_id: &str) -> Result<TerminalGridSnapshot, TerminalError> {
        let emu = self.lookup_emulator(session_id)?;
        let guard = emu
            .lock()
            .map_err(|_| TerminalError::Pty("terminal emulator lock poisoned".into()))?;
        Ok(guard.snapshot())
    }

    pub fn take_screen_delta(&self, session_id: &str) -> Result<TerminalGridDelta, TerminalError> {
        let emu = self.lookup_emulator(session_id)?;
        let mut guard = emu
            .lock()
            .map_err(|_| TerminalError::Pty("terminal emulator lock poisoned".into()))?;
        Ok(guard.take_delta())
    }

    /// Sets the scrollback offset (lines above the live bottom) for `tab_id` (`session_id`)
    /// so subsequent [`Self::screen_snapshot`] / [`Self::take_screen_delta`] calls render the
    /// scrolled-back history, and notifies wakeup listeners.
    pub fn set_scrollback(&self, tab_id: &str, lines: usize) -> Result<u64, TerminalError> {
        let emu = self.lookup_emulator(tab_id)?;
        let (rev, changed) = {
            let mut guard = emu
                .lock()
                .map_err(|_| TerminalError::Pty("terminal emulator lock poisoned".into()))?;
            guard.set_scrollback_checked(lines)
        };
        if changed {
            let (exited, exit_code) = self
                .pty
                .get_session(tab_id)
                .map_or((false, None), |info| (!info.alive, info.exit_code));
            emit_wakeup(
                &self.wakeup_subscribers,
                &self.wakeup_sink,
                TerminalWakeupEvent {
                    session_id: tab_id.to_owned(),
                    revision: rev,
                    exited,
                    exit_code,
                },
            );
        }
        Ok(rev)
    }

    /// Returns the number of scrollback lines currently buffered for `tab_id` (`session_id`).
    pub fn scrollback_len(&self, tab_id: &str) -> Result<usize, TerminalError> {
        let emu = self.lookup_emulator(tab_id)?;
        let guard = emu
            .lock()
            .map_err(|_| TerminalError::Pty("terminal emulator lock poisoned".into()))?;
        Ok(guard.scrollback_len())
    }

    /// Returns the current scrollback offset (lines above bottom) for `tab_id` (`session_id`).
    pub fn scrollback_offset(&self, tab_id: &str) -> Result<usize, TerminalError> {
        let emu = self.lookup_emulator(tab_id)?;
        let guard = emu
            .lock()
            .map_err(|_| TerminalError::Pty("terminal emulator lock poisoned".into()))?;
        Ok(guard.scrollback())
    }

    pub fn list_sessions(&self) -> Vec<PtySessionInfo> {
        self.pty.list_sessions()
    }

    pub fn get_session(&self, session_id: &str) -> Option<PtySessionInfo> {
        self.pty.get_session(session_id)
    }

    pub fn read_buffer(&self, session_id: &str) -> Result<String, TerminalError> {
        self.pty.read_buffer(session_id)
    }

    pub fn close_session(&self, session_id: &str) -> Result<(), TerminalError> {
        let res = self.pty.close_session(session_id);
        if let Ok(mut guard) = self.emulators.lock() {
            guard.remove(session_id);
        }
        res
    }

    pub fn close_all(&self) {
        self.pty.close_all();
        if let Ok(mut guard) = self.emulators.lock() {
            guard.clear();
        }
    }

    fn lookup_emulator(
        &self,
        session_id: &str,
    ) -> Result<Arc<Mutex<TerminalEmulator>>, TerminalError> {
        let guard = self
            .emulators
            .lock()
            .map_err(|_| TerminalError::Pty("terminal emulator table lock poisoned".into()))?;
        guard
            .get(session_id)
            .cloned()
            .ok_or_else(|| TerminalError::SessionNotFound(session_id.to_owned()))
    }
}

fn emit_wakeup(
    subscribers: &Mutex<Vec<mpsc::Sender<TerminalWakeupEvent>>>,
    sink: &Mutex<Option<TerminalWakeupSink>>,
    event: TerminalWakeupEvent,
) {
    if let Ok(mut guard) = subscribers.lock() {
        guard.retain(|tx| tx.send(event.clone()).is_ok());
    }
    if let Ok(guard) = sink.lock()
        && let Some(cb) = guard.as_ref()
    {
        cb(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot_row_text(snap: &TerminalGridSnapshot, row: u16) -> String {
        snap.row_cells(row)
            .unwrap_or(&[])
            .iter()
            .filter_map(|c| {
                if c.width == 0 {
                    None
                } else if c.text.is_empty() {
                    Some(" ")
                } else {
                    Some(c.text.as_str())
                }
            })
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    #[test]
    fn emulator_tracks_incremental_deltas_sgr_alt_screen_modes_and_resize() {
        let mut emu = TerminalEmulator::new(80, 24, 400);
        emu.process(b"\x1b[32mhello\x1b[0m\r\n");
        let delta1 = emu.take_delta();
        assert!(delta1.full_reset);
        assert_eq!(delta1.changed_rows.len(), 24);
        assert_eq!(
            delta1.changed_rows[0].cells[0].foreground,
            TerminalCellColor::Indexed(2)
        );
        assert_eq!(delta1.changed_rows[0].cells[0].text, "h");

        // Second write modifies only row 1; incremental delta reports only dirty row(s).
        emu.process(b"\x1b[38;2;10;20;30mworld");
        let delta2 = emu.take_delta();
        assert!(!delta2.full_reset);
        assert_eq!(delta2.changed_rows.len(), 1);
        assert_eq!(delta2.changed_rows[0].row, 1);
        assert_eq!(
            delta2.changed_rows[0].cells[0].foreground,
            TerminalCellColor::Rgb([10, 20, 30])
        );

        // Application cursor, bracketed paste, alt screen, cursor visibility
        emu.process(b"\x1b[?1h\x1b[?2004h\x1b[?1049hALT_VIEW\x1b[?25l");
        let alt_delta = emu.take_delta();
        assert!(alt_delta.full_reset);
        assert!(alt_delta.application_cursor);
        assert!(alt_delta.bracketed_paste);
        assert!(alt_delta.alternate_screen);
        assert!(!alt_delta.cursor.expect("cursor").visible);

        // Restore main screen
        emu.process(b"\x1b[?1049l\x1b[?25h");
        let restored = emu.snapshot();
        assert!(!restored.alternate_screen);
        assert!(restored.cursor.expect("cursor").visible);
        assert!(snapshot_row_text(&restored, 0).contains("hello"));
        assert!(snapshot_row_text(&restored, 1).contains("world"));

        // Resize updates dimensions cleanly
        emu.resize(60, 12);
        let resized = emu.snapshot();
        assert_eq!(resized.columns, 60);
        assert_eq!(resized.rows, 12);
        assert_eq!(resized.cells.len(), 60 * 12);
    }

    #[test]
    fn parse_ansi_to_grid_snapshot_handles_scrollback_wide_chars_and_erase() {
        let mut raw = String::new();
        for idx in 1..=450 {
            raw.push_str(&format!("\x1b[32mline-{idx:03}\x1b[0m\tcol2\x1b[K\r\n"));
        }
        raw.push_str("\x1b[36m中文TAIL\x1b[0m   \x1b[3D\x1b[K");

        let snap = parse_ansi_to_grid_snapshot(raw.as_bytes(), 80, 24);
        assert_eq!(snap.columns, 80);
        assert_eq!(snap.rows, 24);
        assert_eq!(snap.cells.len(), 80 * 24);

        let lines: Vec<String> = (0..24).map(|r| snapshot_row_text(&snap, r)).collect();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("line-450") && l.contains("col2"))
        );
        let tail_row = lines
            .iter()
            .position(|l| l.contains("中文TAIL"))
            .expect("tail row");
        let row_cells = snap.row_cells(tail_row as u16).expect("row");
        assert_eq!(row_cells[0].text, "中");
        assert_eq!(row_cells[0].width, 2);
        assert_eq!(row_cells[1].width, 0);
        assert_eq!(row_cells[0].foreground, TerminalCellColor::Indexed(6));
    }

    #[test]
    fn terminal_service_delivers_event_driven_wakeups_and_screen_deltas() {
        let temp = tempfile::tempdir().expect("temp dir");
        let pty = Arc::new(PtySessionManager::new());
        let service = LiliaPtyTerminalService::new(pty);
        let sub = service.subscribe_wakeups();

        let info = service
            .spawn_session(temp.path(), None, 80, 24)
            .expect("spawn pty session");
        service
            .write_input(&info.session_id, b"echo LILIA_WAKEUP_OK\r\n")
            .expect("write input");

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut saw_marker = false;
        while std::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let Ok(ev) = sub.recv_timeout(remaining) else {
                break;
            };
            if ev.session_id != info.session_id || ev.exited {
                continue;
            }
            let delta = service
                .take_screen_delta(&info.session_id)
                .expect("take delta");
            assert_eq!(delta.columns, 80);
            assert_eq!(delta.rows, 24);
            let snap = service.screen_snapshot(&info.session_id).expect("snapshot");
            if (0..snap.rows).any(|r| snapshot_row_text(&snap, r).contains("LILIA_WAKEUP_OK")) {
                saw_marker = true;
                break;
            }
        }
        assert!(
            saw_marker,
            "expected event-driven wakeup to render LILIA_WAKEUP_OK"
        );

        service
            .close_session(&info.session_id)
            .expect("close session");
    }

    #[test]
    fn terminal_service_exposes_scrollback_len_and_renders_scrolled_snapshot() {
        let mut emu = TerminalEmulator::new(80, 5, 100);
        for i in 1..=20 {
            emu.process(format!("row-{i:02}\r\n").as_bytes());
        }
        assert!(emu.scrollback_len() >= 15);
        let bottom = emu.snapshot();
        assert!(snapshot_row_text(&bottom, 0).contains("row-17"));

        emu.set_scrollback(10);
        let scrolled = emu.snapshot();
        assert_eq!(emu.scrollback(), 10);
        assert!(snapshot_row_text(&scrolled, 0).contains("row-07"));

        let temp = tempfile::tempdir().expect("temp dir");
        let pty = Arc::new(PtySessionManager::new());
        let service = LiliaPtyTerminalService::new(pty);
        let info = service
            .spawn_session(temp.path(), None, 80, 10)
            .expect("spawn pty session");
        let len0 = service
            .scrollback_len(&info.session_id)
            .expect("scrollback_len");
        assert_eq!(len0, 0);

        // Emit >10 lines in the live PTY so scrollback fills, then scroll back via service API.
        if cfg!(windows) {
            service
                .write_input(
                    &info.session_id,
                    b"for /L %i in (1,1,25) do @echo SB_LINE_%i\r\n",
                )
                .expect("write loop");
        } else {
            service
                .write_input(
                    &info.session_id,
                    b"i=1; while [ $i -le 25 ]; do echo SB_LINE_$i; i=$((i+1)); done\n",
                )
                .expect("write loop");
        }

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if service.scrollback_len(&info.session_id).unwrap_or(0) >= 5 {
                let snap = service.screen_snapshot(&info.session_id).expect("snap");
                if (0..snap.rows).any(|r| snapshot_row_text(&snap, r).contains("SB_LINE_25")) {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        let total_sb = service
            .scrollback_len(&info.session_id)
            .expect("scrollback_len after output");
        assert!(
            total_sb >= 5,
            "expected buffered scrollback >= 5, got {total_sb}"
        );
        let bottom_snap = service
            .screen_snapshot(&info.session_id)
            .expect("bottom snap");
        service
            .set_scrollback(&info.session_id, 5)
            .expect("set_scrollback");
        assert_eq!(service.scrollback_offset(&info.session_id).unwrap(), 5);
        let scrolled_snap = service
            .screen_snapshot(&info.session_id)
            .expect("scrolled snap");
        assert_ne!(bottom_snap.cells, scrolled_snap.cells);

        service
            .close_session(&info.session_id)
            .expect("close session");
    }

    #[test]
    fn clamped_scrollback_emits_no_phantom_wakeup_and_preserves_exit_state() {
        let mut emu = TerminalEmulator::new(80, 5, 10);
        // With 0 scrollback lines, scrolling to 100 clamps to 0 and must not bump revision.
        let (rev_before, changed) = emu.set_scrollback_checked(100);
        assert!(!changed);
        assert_eq!(emu.scrollback(), 0);
        assert_eq!(rev_before, 0);

        let service = LiliaPtyTerminalService::new(Arc::new(PtySessionManager::new()));
        let rx = service.subscribe_wakeups();
        // No shell behind this session, so every wakeup comes from the calls below.
        let quiet = Arc::new(Mutex::new(emu));
        service
            .emulators
            .lock()
            .expect("emulators")
            .insert("quiet".to_owned(), Arc::clone(&quiet));
        assert_eq!(service.set_scrollback("quiet", 50).expect("clamped"), 0);
        assert!(
            rx.try_recv().is_err(),
            "clamped no-op scrollback must not emit phantom wakeup"
        );

        quiet
            .lock()
            .expect("emulator")
            .process("line\r\n".repeat(20).as_bytes());
        let rev = service.set_scrollback("quiet", 50).expect("scroll to top");
        assert_eq!(rx.try_recv().expect("scroll wakeup").revision, rev);
        assert_eq!(service.set_scrollback("quiet", 60).expect("at top"), rev);
        assert!(
            rx.try_recv().is_err(),
            "scrolling past the top must not emit phantom wakeup"
        );

        #[cfg(unix)]
        {
            let temp = tempfile::tempdir().expect("temp dir");
            let info = service
                .spawn_session(temp.path(), Some("/bin/sh"), 80, 10)
                .expect("spawn pty session");
            service
                .write_input(
                    &info.session_id,
                    b"i=0; while [ $i -lt 25 ]; do echo $i; i=$((i+1)); done; exit 7\n",
                )
                .expect("write input");
            let exit = loop {
                let event = rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("shell exit wakeup");
                if event.exit_code.is_some() {
                    break event;
                }
            };
            assert_eq!(exit.exit_code, Some(7));
            // The shell's end can be known before its last output is read.
            while service
                .scrollback_len(&info.session_id)
                .expect("scrollback")
                < 5
            {
                rx.recv_timeout(Duration::from_secs(10))
                    .expect("late output");
            }

            let rev = service
                .set_scrollback(&info.session_id, 5)
                .expect("scroll after exit");
            let scrolled = loop {
                let event = rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("scroll wakeup");
                if event.revision == rev {
                    break event;
                }
            };
            assert_eq!(
                scrolled,
                TerminalWakeupEvent {
                    revision: rev,
                    ..exit
                }
            );
            service
                .close_session(&info.session_id)
                .expect("close session");
        }
    }

    /// The shell has left its terminal. It ends with code 7 once something is written to `gate`.
    #[cfg(unix)]
    fn shell_without_terminal(
        directory: &Path,
    ) -> (LiliaPtyTerminalService, TerminalWakeupSubscription, String) {
        let service = LiliaPtyTerminalService::new(Arc::new(PtySessionManager::new()));
        let wakeups = service.subscribe_wakeups();
        let info = service
            .spawn_session(directory, Some("/bin/sh"), 80, 10)
            .expect("spawn pty session");
        let leave = b"mkfifo gate; trap '' HUP; exec sh -c 'read x < gate; exit 7' <&- >&- 2>&-\n";
        service
            .write_input(&info.session_id, leave)
            .expect("write input");
        assert_eq!(next_exit(&wakeups), None);
        (service, wakeups, info.session_id)
    }

    #[cfg(unix)]
    fn next_exit(wakeups: &TerminalWakeupSubscription) -> Option<i32> {
        loop {
            let event = wakeups
                .recv_timeout(Duration::from_secs(60))
                .expect("wakeup");
            if event.exited {
                return event.exit_code;
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_that_ends_after_its_output_still_reports_its_exit_code() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (service, wakeups, id) = shell_without_terminal(temp.path());
        let shown = service.get_session(&id).expect("session");
        assert!(!shown.alive && shown.exit_code.is_none());

        std::fs::write(temp.path().join("gate"), "\n").expect("open the gate");
        assert_eq!(next_exit(&wakeups), Some(7));
        let shown = service.get_session(&id).expect("session");
        assert_eq!(shown.exit_code, Some(7));
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_that_left_its_terminal_can_be_closed() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (service, _wakeups, id) = shell_without_terminal(temp.path());
        service.close_session(&id).expect("close session");
        assert!(service.list_sessions().is_empty());
    }
}
