use std::sync::{Condvar, Mutex, OnceLock};

use crate::PlatformResult;

/// Keeps the machine awake while a remote session is active.
///
/// Only Windows exposes a process-scoped switch today; elsewhere this is a
/// no-op so callers do not need platform branches.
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

#[cfg(any(not(windows), test))]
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
}
