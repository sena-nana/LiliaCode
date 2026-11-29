use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use lilia_plugin_workspace::{WorkspaceError, WorkspaceSandbox};

use crate::env::filtered_environment;
use crate::{TerminalError, TerminalExecOutput, TerminalExecRequest, TerminalPluginConfig};

const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(10);
const TIMEOUT_PIPE_DRAIN_GRACE: Duration = Duration::from_millis(250);
const PIPE_READ_CHUNK_BYTES: usize = 8 * 1024;

/// Executes a direct program + args command inside `sandbox` with a cleared/filtered
/// environment, bounded stdout/stderr capture, and wall-clock timeout enforcement.
pub fn run_sandboxed_command(
    sandbox: &WorkspaceSandbox,
    config: &TerminalPluginConfig,
    request: &TerminalExecRequest,
) -> Result<TerminalExecOutput, TerminalError> {
    if request.program.trim().is_empty() || request.program.contains('\0') {
        return Err(TerminalError::InvalidInput(
            "program must be a non-empty executable name without null bytes".into(),
        ));
    }
    if config.max_timeout_ms == 0 {
        return Err(TerminalError::InvalidInput(
            "max_timeout_ms must be greater than zero".into(),
        ));
    }
    if config.max_output_bytes == 0 {
        return Err(TerminalError::InvalidInput(
            "max_output_bytes must be greater than zero".into(),
        ));
    }
    if request.timeout_ms == Some(0) {
        return Err(TerminalError::InvalidInput(
            "timeout_ms must be greater than zero".into(),
        ));
    }
    if request.max_output_bytes == Some(0) {
        return Err(TerminalError::InvalidInput(
            "max_output_bytes must be greater than zero".into(),
        ));
    }

    let resolved_cwd = resolve_working_directory(sandbox, request.cwd.as_deref())?;
    let timeout_ms = request
        .timeout_ms
        .unwrap_or(config.max_timeout_ms)
        .min(config.max_timeout_ms);
    let max_output_bytes = request
        .max_output_bytes
        .unwrap_or(config.max_output_bytes)
        .min(config.max_output_bytes);

    let env = filtered_environment();
    let start = Instant::now();
    let deadline = start + Duration::from_millis(timeout_ms);

    let mut command = Command::new(&request.program);
    command
        .args(&request.args)
        .current_dir(&resolved_cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command.spawn().map_err(|source| TerminalError::Spawn {
        program: request.program.clone(),
        source,
    })?;

    let remaining_budget = Arc::new(AtomicUsize::new(max_output_bytes));
    let truncated = Arc::new(AtomicBool::new(false));

    let stdout_rx = spawn_pipe_reader(
        child.stdout.take(),
        Arc::clone(&remaining_budget),
        Arc::clone(&truncated),
    );
    let stderr_rx = spawn_pipe_reader(
        child.stderr.take(),
        Arc::clone(&remaining_budget),
        Arc::clone(&truncated),
    );

    let mut timed_out = false;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break Some(status),
            None => {
                let now = Instant::now();
                if now >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(CHILD_POLL_INTERVAL));
            }
        }
    };

    let stdout_bytes = collect_pipe_bytes(stdout_rx, timed_out);
    let stderr_bytes = collect_pipe_bytes(stderr_rx, timed_out);
    let was_truncated = truncated.load(Ordering::Acquire);

    let stdout = decode_output(stdout_bytes, was_truncated);
    let stderr = decode_output(stderr_bytes, was_truncated);
    let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let exit_code = if timed_out {
        None
    } else {
        status.and_then(|s| s.code())
    };

    Ok(TerminalExecOutput {
        exit_code,
        timed_out,
        stdout,
        stderr,
        truncated: was_truncated,
        duration_ms,
    })
}

fn resolve_working_directory(
    sandbox: &WorkspaceSandbox,
    cwd: Option<&str>,
) -> Result<PathBuf, TerminalError> {
    let Some(raw_cwd) = cwd else {
        return Ok(sandbox.root().to_path_buf());
    };
    if raw_cwd.trim().is_empty() || raw_cwd == "." {
        return Ok(sandbox.root().to_path_buf());
    }
    let resolved = sandbox.resolve_existing(raw_cwd)?;
    if !resolved.is_dir() {
        return Err(TerminalError::Workspace(WorkspaceError::NotADirectory {
            path: raw_cwd.to_owned(),
        }));
    }
    Ok(resolved)
}

fn spawn_pipe_reader<R: Read + Send + 'static>(
    pipe: Option<R>,
    remaining_budget: Arc<AtomicUsize>,
    truncated: Arc<AtomicBool>,
) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut captured = Vec::new();
        if let Some(mut reader) = pipe {
            let mut chunk = [0u8; PIPE_READ_CHUNK_BYTES];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let granted = claim_budget(&remaining_budget, n);
                        if granted > 0 {
                            captured.extend_from_slice(&chunk[..granted]);
                        }
                        if granted < n {
                            truncated.store(true, Ordering::Release);
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
        let _ = tx.send(captured);
    });
    rx
}

fn claim_budget(remaining: &AtomicUsize, want: usize) -> usize {
    let mut granted = 0;
    let _ = remaining.fetch_update(Ordering::AcqRel, Ordering::Acquire, |avail| {
        let take = avail.min(want);
        granted = take;
        Some(avail - take)
    });
    granted
}

fn collect_pipe_bytes(rx: mpsc::Receiver<Vec<u8>>, timed_out: bool) -> Vec<u8> {
    if timed_out {
        rx.recv_timeout(TIMEOUT_PIPE_DRAIN_GRACE)
            .unwrap_or_default()
    } else {
        rx.recv().unwrap_or_default()
    }
}

fn decode_output(mut bytes: Vec<u8>, truncated: bool) -> String {
    if truncated {
        trim_incomplete_utf8_tail(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn trim_incomplete_utf8_tail(bytes: &mut Vec<u8>) {
    let trim_limit = bytes.len().saturating_sub(3);
    while bytes.len() > trim_limit {
        let check_from = bytes.len().saturating_sub(4);
        if std::str::from_utf8(&bytes[check_from..]).is_ok() {
            break;
        }
        // Only trim trailing continuation/lead bytes that could be a split codepoint.
        if bytes.last().is_some_and(|b| *b >= 0x80) {
            bytes.pop();
        } else {
            break;
        }
    }
}
