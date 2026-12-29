//! Exclusive write access to one `LILIA_HOME`.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::LiliaDataPaths;

const RETRY_INTERVAL: Duration = Duration::from_millis(50);

/// The program holding a [`HomeWriter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriterRole {
    Desktop,
    Service,
    /// A short-lived tool, such as a one-shot `lilia-service` command.
    Command,
}

impl WriterRole {
    fn label(self) -> &'static str {
        match self {
            Self::Desktop => "LiliaCode 桌面应用",
            Self::Service => "LiliaCode 后台服务",
            Self::Command => "LiliaCode 命令行操作",
        }
    }
}

/// Who holds the lock. Only used to tell the user; never to decide whether the lock is held.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriterHolder {
    pub role: WriterRole,
    pub pid: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum HomeWriterError {
    #[error("{}正在使用同一份数据，无法同时启动。请先将其退出，再重试。", holder_label(.holder))]
    Busy {
        home: PathBuf,
        /// `None` when the holder has not recorded itself yet.
        holder: Option<WriterHolder>,
    },
    #[error("无法锁定数据目录 {}：{source}", .home.display())]
    Io {
        home: PathBuf,
        source: std::io::Error,
    },
}

fn holder_label(holder: &Option<WriterHolder>) -> &'static str {
    holder
        .as_ref()
        .map_or("另一个 LiliaCode 程序", |holder| holder.role.label())
}

/// Proof that this process is the only writer of a `LILIA_HOME`.
///
/// Backed by an OS file lock on `run/writer.lock`, so a crashed holder never blocks the next one.
/// Clones share the lock. Every writable store keeps one, so the home is released only once nothing
/// in this process can write it any more.
#[derive(Clone, Debug)]
pub struct HomeWriter {
    held: Arc<HeldLock>,
}

#[derive(Debug)]
struct HeldLock {
    paths: LiliaDataPaths,
    lock: File,
}

impl HomeWriter {
    pub fn acquire(paths: &LiliaDataPaths, role: WriterRole) -> Result<Self, HomeWriterError> {
        let io_error = |source| HomeWriterError::Io {
            home: paths.home().to_path_buf(),
            source,
        };
        let lock_path = paths.writer_lock();
        if let Some(run_dir) = lock_path.parent() {
            fs::create_dir_all(run_dir).map_err(io_error)?;
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(io_error)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(HomeWriterError::Busy {
                    home: paths.home().to_path_buf(),
                    holder: read_holder(&paths.writer_holder()),
                });
            }
            Err(TryLockError::Error(source)) => return Err(io_error(source)),
        }
        #[cfg(unix)]
        crate::privacy::protect(paths);
        // Windows denies other processes any read of a locked file, so the holder lives beside it.
        let holder_path = paths.writer_holder();
        let holder = WriterHolder {
            role,
            pid: std::process::id(),
        };
        if write_holder(&holder_path, &holder).is_err() {
            let _ = fs::remove_file(&holder_path);
        }
        Ok(Self {
            held: Arc::new(HeldLock {
                paths: paths.clone(),
                lock,
            }),
        })
    }

    /// Like [`Self::acquire`], but waits up to `patience` for a holder that may be about to finish.
    /// The service runs until it is stopped, so it is not waited for.
    pub fn acquire_within(
        paths: &LiliaDataPaths,
        role: WriterRole,
        patience: Duration,
    ) -> Result<Self, HomeWriterError> {
        Self::acquire_unless(paths, role, patience, || false)
            .map(|writer| writer.expect("nothing asked to stop waiting"))
    }

    /// [`Self::acquire_within`] that calls `stop` before every attempt and returns `None` once it
    /// answers `true`.
    pub fn acquire_unless(
        paths: &LiliaDataPaths,
        role: WriterRole,
        patience: Duration,
        mut stop: impl FnMut() -> bool,
    ) -> Result<Option<Self>, HomeWriterError> {
        let deadline = Instant::now() + patience;
        let mut service_seen = false;
        loop {
            if stop() {
                return Ok(None);
            }
            let error = match Self::acquire(paths, role) {
                Ok(writer) => return Ok(Some(writer)),
                Err(error) => error,
            };
            let HomeWriterError::Busy { holder, .. } = &error else {
                return Err(error);
            };
            let service = holder
                .as_ref()
                .is_some_and(|holder| holder.role == WriterRole::Service);
            // A new holder replaces the record of a crashed service just after it took the lock, so
            // one sighting may be out of date.
            if (service && service_seen) || Instant::now() >= deadline {
                return Err(error);
            }
            service_seen = service;
            std::thread::sleep(RETRY_INTERVAL);
        }
    }

    pub fn paths(&self) -> &LiliaDataPaths {
        &self.held.paths
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.paths.writer_holder());
        // Closing the file is not enough while a just-forked child still shares the descriptor.
        let _ = self.lock.unlock();
    }
}

fn read_holder(path: &Path) -> Option<WriterHolder> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn write_holder(path: &Path, holder: &WriterHolder) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec(holder)?)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};

    use super::*;

    const HOLD_HOME_ENV: &str = "LILIA_TEST_HOLD_WRITER_HOME";
    const OUTLIVE_HOME_ENV: &str = "LILIA_TEST_OUTLIVE_WRITER_HOME";

    #[test]
    #[ignore = "helper process of the tests below"]
    fn outlive_the_holder_process() {
        let Some(home) = std::env::var_os(OUTLIVE_HOME_ENV).map(PathBuf::from) else {
            return;
        };
        fs::write(home.join("child-started"), "").unwrap();
        if wait_for(&home.join("ping")) {
            fs::write(home.join("pong"), "").unwrap();
        }
    }

    fn helper(name: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", name, "--ignored", "--nocapture"]);
        command
    }

    fn wait_for(path: &Path) -> bool {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !path.exists() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    #[test]
    #[ignore = "helper process of the tests below"]
    fn hold_writer_in_child_process() {
        let Some(home) = std::env::var_os(HOLD_HOME_ENV) else {
            return;
        };
        let _writer =
            HomeWriter::acquire(&LiliaDataPaths::from_home(&home), WriterRole::Service).unwrap();
        // Like an MCP server or a shell command, it is started while the lock is held.
        let mut child = helper("writer::tests::outlive_the_holder_process")
            .env(OUTLIVE_HOME_ENV, &home)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        assert!(wait_for(&Path::new(&home).join("child-started")));
        println!("\nheld");
        std::thread::sleep(Duration::from_secs(120));
        child.wait().unwrap();
    }

    fn spawn_holder(home: &Path) -> Child {
        let mut child = helper("writer::tests::hold_writer_in_child_process")
            .env(HOLD_HOME_ENV, home)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let held = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .any(|line| line == "held");
        assert!(held, "child never acquired the lock");
        child
    }

    #[test]
    fn a_killed_holder_process_releases_the_home_although_its_child_survives() {
        let home = tempfile::tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        let mut child = spawn_holder(home.path());

        match HomeWriter::acquire(&paths, WriterRole::Desktop) {
            Err(HomeWriterError::Busy { holder, .. }) => assert_eq!(
                holder,
                Some(WriterHolder {
                    role: WriterRole::Service,
                    pid: child.id(),
                })
            ),
            other => panic!("expected the child to block us, got {other:?}"),
        }

        child.kill().unwrap();
        child.wait().unwrap();
        assert!(
            paths.writer_holder().exists(),
            "a killed holder cannot clean up after itself"
        );
        let _writer =
            HomeWriter::acquire(&paths, WriterRole::Desktop).expect("the OS released the lock");
        fs::write(home.path().join("ping"), "").unwrap();
        assert!(
            wait_for(&home.path().join("pong")),
            "the holder's child must still be running"
        );
    }

    #[test]
    fn dropping_the_writer_releases_only_its_own_home() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let first = LiliaDataPaths::from_home(first.path());
        let second = LiliaDataPaths::from_home(second.path());

        let writer = HomeWriter::acquire(&first, WriterRole::Desktop).unwrap();
        let _other = HomeWriter::acquire(&second, WriterRole::Service).unwrap();
        assert!(matches!(
            HomeWriter::acquire(&first, WriterRole::Service),
            Err(HomeWriterError::Busy { .. })
        ));

        drop(writer);
        assert!(HomeWriter::acquire(&first, WriterRole::Service).is_ok());
        assert!(matches!(
            HomeWriter::acquire(&second, WriterRole::Desktop),
            Err(HomeWriterError::Busy { .. })
        ));
    }

    #[test]
    fn waiting_outlasts_a_short_holder_but_not_the_service() {
        let home = tempfile::tempdir().unwrap();
        let paths = LiliaDataPaths::from_home(home.path());
        let patience = Duration::from_secs(20);

        let command = HomeWriter::acquire(&paths, WriterRole::Command).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(command);
        });
        let service = HomeWriter::acquire_within(&paths, WriterRole::Service, patience).unwrap();
        release.join().unwrap();

        let started = Instant::now();
        assert!(matches!(
            HomeWriter::acquire_within(&paths, WriterRole::Desktop, patience),
            Err(HomeWriterError::Busy { .. })
        ));
        assert!(started.elapsed() < patience / 2);
        drop(service);
    }
}
