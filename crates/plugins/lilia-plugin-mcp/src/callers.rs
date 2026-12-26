use std::cell::RefCell;
use std::sync::{Mutex, MutexGuard};

thread_local! {
    static CALLER: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Runs `call`, whose requests to servers count as those of `session_id`.
pub(crate) fn calling_for<T>(session_id: Option<&str>, call: impl FnOnce() -> T) -> T {
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CALLER.set(self.0.take());
        }
    }
    let _restore = Restore(CALLER.replace(session_id.map(str::to_owned)));
    call()
}

/// The sessions that wait for an answer of one server.
#[derive(Default)]
pub(crate) struct Callers(Mutex<Vec<String>>);

impl Callers {
    /// Counts the session this thread calls for until the returned value is dropped.
    pub(crate) fn enter(&self) -> Waiting<'_> {
        let session = CALLER.with_borrow(Clone::clone);
        self.lock().extend(session.clone());
        Waiting {
            callers: self,
            session,
        }
    }

    /// Those that may have caused what the server just sent: the one whose answer this thread
    /// reads, or else all that wait.
    pub(crate) fn of_message(&self) -> Vec<String> {
        if let Some(session) = CALLER.with_borrow(Clone::clone) {
            return vec![session];
        }
        let mut sessions = self.lock().clone();
        sessions.sort();
        sessions.dedup();
        sessions
    }

    fn lock(&self) -> MutexGuard<'_, Vec<String>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

pub(crate) struct Waiting<'a> {
    callers: &'a Callers,
    session: Option<String>,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let Some(session) = &self.session else {
            return;
        };
        let mut sessions = self.callers.lock();
        if let Some(index) = sessions.iter().position(|waiting| waiting == session) {
            sessions.swap_remove(index);
        }
    }
}
