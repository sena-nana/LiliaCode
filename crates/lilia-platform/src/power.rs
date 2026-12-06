use std::sync::{Condvar, Mutex, OnceLock};

use crate::PlatformResult;

/// Keeps the machine awake while a remote session is active.
///
/// - Windows: `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`
/// - macOS: `caffeinate -i -w <pid>`
/// - Linux: `systemd-inhibit --what=idle:sleep --mode=block cat`
#[cfg(all(windows, not(test)))]
pub fn set_system_awake(active: bool) -> PlatformResult<()> {
    use windows::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };

    let flags = if active {
        ES_CONTINUOUS | ES_SYSTEM_REQUIRED
    } else {
        ES_CONTINUOUS
    };
    let previous = unsafe { SetThreadExecutionState(flags) };
    if previous.0 == 0 {
        return Err(crate::PlatformError::new(
            "system_awake_failed",
            "SetThreadExecutionState failed",
            true,
        ));
    }
    Ok(())
}

#[allow(dead_code)]
fn reap_if_exited(slot: &mut Option<std::process::Child>) -> bool {
    if let Some(child) = slot.as_mut() {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => {
                let _ = slot.take();
                return true;
            }
            Ok(None) => return false,
        }
    }
    false
}

#[cfg(all(target_os = "macos", not(test)))]
pub fn set_system_awake(active: bool) -> PlatformResult<()> {
    static CAFFEINATE_CHILD: OnceLock<Mutex<Option<std::process::Child>>> = OnceLock::new();
    let slot = CAFFEINATE_CHILD.get_or_init(|| Mutex::new(None));
    let mut guard = slot
        .lock()
        .map_err(|_| crate::PlatformError::new("system_awake_lock", "caffeinate mutex poisoned", true))?;
    if active {
        reap_if_exited(&mut guard);
        if guard.is_none() {
            let pid = std::process::id().to_string();
            let child = std::process::Command::new("caffeinate")
                .args(["-i", "-w", &pid])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|err| {
                    crate::PlatformError::new(
                        "system_awake_failed",
                        format!("failed to spawn caffeinate: {err}"),
                        true,
                    )
                })?;
            *guard = Some(child);
        }
    } else if let Some(mut child) = guard.take() {
        if child.try_wait().ok().flatten().is_none() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    Ok(())
}

#[cfg(all(target_os = "linux", not(test)))]
pub fn set_system_awake(active: bool) -> PlatformResult<()> {
    static INHIBIT_CHILD: OnceLock<Mutex<Option<std::process::Child>>> = OnceLock::new();
    let slot = INHIBIT_CHILD.get_or_init(|| Mutex::new(None));
    let mut guard = slot
        .lock()
        .map_err(|_| crate::PlatformError::new("system_awake_lock", "inhibit mutex poisoned", true))?;
    if active {
        reap_if_exited(&mut guard);
        if guard.is_none() {
            let child = std::process::Command::new("systemd-inhibit")
                .args([
                    "--what=idle:sleep",
                    "--who=LiliaCode",
                    "--why=Remote control keep-awake active",
                    "--mode=block",
                    "cat",
                ])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|err| {
                    crate::PlatformError::new(
                        "system_awake_failed",
                        format!("failed to spawn systemd-inhibit: {err}"),
                        true,
                    )
                })?;
            *guard = Some(child);
        }
    } else if let Some(mut child) = guard.take() {
        drop(child.stdin.take());
        if child.try_wait().ok().flatten().is_none() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    Ok(())
}

#[cfg(any(not(any(windows, target_os = "macos", target_os = "linux")), test))]
pub fn set_system_awake(_active: bool) -> PlatformResult<()> {
    Ok(())
}

struct KeepAwakeState {
    active_guards: usize,
    applied_active: bool,
    generation: u64,
    completed_generation: u64,
    last_result: PlatformResult<()>,
}

struct KeepAwakeController {
    lock: Mutex<KeepAwakeState>,
    worker_wake: Condvar,
    caller_wake: Condvar,
}

impl KeepAwakeController {
    fn global() -> &'static Self {
        static CONTROLLER: OnceLock<KeepAwakeController> = OnceLock::new();
        CONTROLLER.get_or_init(|| KeepAwakeController {
            lock: Mutex::new(KeepAwakeState {
                active_guards: 0,
                applied_active: false,
                generation: 0,
                completed_generation: 0,
                last_result: Ok(()),
            }),
            worker_wake: Condvar::new(),
            caller_wake: Condvar::new(),
        })
    }

    fn ensure_worker_started(&'static self) {
        static STARTED: OnceLock<()> = OnceLock::new();
        STARTED.get_or_init(|| {
            let _ = std::thread::Builder::new()
                .name("lilia-keep-awake".to_string())
                .spawn(move || self.worker_loop());
        });
    }

    fn worker_loop(&self) {
        let mut guard = match self.lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        loop {
            while guard.completed_generation == guard.generation {
                guard = match self.worker_wake.wait(guard) {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
            let target = guard.active_guards > 0;
            let generation = guard.generation;
            let result = if target == guard.applied_active {
                Ok(())
            } else {
                let res = set_system_awake(target);
                if res.is_ok() {
                    guard.applied_active = target;
                }
                res
            };
            guard.last_result = result;
            guard.completed_generation = generation;
            self.caller_wake.notify_all();
        }
    }

    fn acquire(&'static self) -> PlatformResult<()> {
        self.ensure_worker_started();
        let mut guard = match self.lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.active_guards += 1;
        if !guard.applied_active {
            guard.generation += 1;
            let expected_gen = guard.generation;
            self.worker_wake.notify_one();
            while guard.completed_generation < expected_gen {
                guard = match self.caller_wake.wait(guard) {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
            if !guard.applied_active && guard.active_guards > 0 {
                let err = guard.last_result.clone();
                if let Err(err) = err {
                    guard.active_guards = guard.active_guards.saturating_sub(1);
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    fn release(&'static self) {
        self.ensure_worker_started();
        let mut guard = match self.lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.active_guards = guard.active_guards.saturating_sub(1);
        if guard.active_guards == 0 && guard.applied_active {
            guard.generation += 1;
            let expected_gen = guard.generation;
            self.worker_wake.notify_one();
            while guard.completed_generation < expected_gen {
                guard = match self.caller_wake.wait(guard) {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
        }
    }

    fn active_count(&self) -> usize {
        match self.lock.lock() {
            Ok(guard) => guard.active_guards,
            Err(poisoned) => poisoned.into_inner().active_guards,
        }
    }
}

/// Process-scoped RAII guard keeping the host awake while active.
///
/// All OS wake-lock transitions are executed on a dedicated background thread so
/// Windows `SetThreadExecutionState` remains bound to a persistent thread and is
/// reliably cleared when the final guard drops.
#[derive(Debug)]
pub struct KeepAwakeGuard {
    released: bool,
}

impl KeepAwakeGuard {
    /// Acquires a keep-awake lease. Releases automatically on drop.
    pub fn acquire() -> PlatformResult<Self> {
        KeepAwakeController::global().acquire()?;
        Ok(Self { released: false })
    }

    /// Explicitly releases this keep-awake lease.
    pub fn release(mut self) {
        if !self.released {
            self.released = true;
            KeepAwakeController::global().release();
        }
    }
}

impl Drop for KeepAwakeGuard {
    fn drop(&mut self) {
        if !self.released {
            self.released = true;
            KeepAwakeController::global().release();
        }
    }
}

/// Returns the number of currently active [`KeepAwakeGuard`] leases in this process.
pub fn active_keep_awake_count() -> usize {
    KeepAwakeController::global().active_count()
}

#[cfg(test)]
mod tests {
    use super::*;

    static POWER_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn keep_awake_guard_refcounts_and_releases_on_drop() {
        let _serial = POWER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let baseline = active_keep_awake_count();
        {
            let g1 = KeepAwakeGuard::acquire().expect("acquire g1");
            assert_eq!(active_keep_awake_count(), baseline + 1);
            {
                let g2 = KeepAwakeGuard::acquire().expect("acquire g2");
                assert_eq!(active_keep_awake_count(), baseline + 2);
                g2.release();
                assert_eq!(active_keep_awake_count(), baseline + 1);
            }
            assert_eq!(active_keep_awake_count(), baseline + 1);
            drop(g1);
        }
        assert_eq!(active_keep_awake_count(), baseline);
    }

    #[test]
    fn keep_awake_guard_concurrent_acquire_and_drop_never_deadlocks_or_leaks() {
        let _serial = POWER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let baseline = active_keep_awake_count();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(|| {
                    for _ in 0..25 {
                        let guard = KeepAwakeGuard::acquire().expect("concurrent acquire");
                        std::thread::yield_now();
                        drop(guard);
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("worker thread must not panic");
        }
        assert_eq!(active_keep_awake_count(), baseline);
        let applied = KeepAwakeController::global()
            .lock
            .lock()
            .expect("lock")
            .applied_active;
        assert_eq!(applied, baseline > 0);
    }

    #[test]
    fn reap_if_exited_clears_finished_child_handles_for_respawn() {
        #[cfg(windows)]
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "exit", "0"])
            .spawn()
            .expect("spawn exited child");
        #[cfg(not(windows))]
        let mut child = std::process::Command::new("true")
            .spawn()
            .expect("spawn exited child");

        let _ = child.wait().expect("wait child");
        let mut slot = Some(child);
        assert!(reap_if_exited(&mut slot));
        assert!(slot.is_none());
        assert!(!reap_if_exited(&mut slot));
    }
}
