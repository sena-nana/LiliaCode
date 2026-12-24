use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};

use lilia_contracts::{ProductEvent, ProductEventSequence, ProductResult};

use crate::ProductService;

/// Reads the event log as it grows. It keeps neither the service nor its store alive: once every
/// other owner let go of the service, [`Self::next`] ends.
pub struct Subscription {
    signal: Arc<Signal>,
    service: Weak<ProductService>,
    cursor: ProductEventSequence,
    /// Whether the log may hold more than was read, without a signal for it.
    more: bool,
}

/// New events and the service to look up what they are about. Drop it before waiting again,
/// because the service lives as long as this does.
pub struct News {
    pub events: Vec<ProductEvent>,
    pub service: Arc<ProductService>,
}

#[derive(Default)]
struct Signal {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    unseen: Option<ProductEventSequence>,
    closed: bool,
}

/// Writers only leave a number behind, so no subscriber can hold them up.
#[derive(Default)]
pub(crate) struct Subscribers(Mutex<Vec<Weak<Signal>>>);

impl Subscription {
    /// Waits for events after the last ones returned. `None` once the service is gone. After an
    /// error the same events are read again when the next one arrives.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<ProductResult<News>> {
        loop {
            if !self.more && self.signal.wait()? <= self.cursor {
                continue;
            }
            self.more = false;
            let service = self.service.upgrade()?;
            let page = match service.events_after(self.cursor, PAGE) {
                Ok(page) => page,
                Err(error) => return Some(Err(error)),
            };
            self.more = page.next.is_some();
            if let Some(last) = page.items.last() {
                self.cursor = last.sequence;
                return Some(Ok(News {
                    events: page.items,
                    service,
                }));
            }
        }
    }
}

const PAGE: u32 = 100;

impl Signal {
    fn wait(&self) -> Option<ProductEventSequence> {
        self.changed
            .wait_while(lock(&self.state), |state| {
                state.unseen.is_none() && !state.closed
            })
            .unwrap_or_else(PoisonError::into_inner)
            .unseen
            .take()
    }
}

impl Subscribers {
    pub fn subscribe(
        &self,
        service: Weak<ProductService>,
        cursor: ProductEventSequence,
    ) -> Subscription {
        let signal = Arc::new(Signal::default());
        lock(&self.0).push(Arc::downgrade(&signal));
        Subscription {
            signal,
            service,
            cursor,
            more: true,
        }
    }

    /// Commits can be announced out of order; the highest number wins.
    pub fn announce(&self, sequence: ProductEventSequence) {
        self.update(|state| state.unseen = state.unseen.max(Some(sequence)));
    }

    fn update(&self, change: impl Fn(&mut State)) {
        lock(&self.0).retain(|signal| {
            let Some(signal) = signal.upgrade() else {
                return false;
            };
            change(&mut lock(&signal.state));
            signal.changed.notify_all();
            true
        });
    }
}

impl Drop for Subscribers {
    fn drop(&mut self) {
        self.update(|state| state.closed = true);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use lilia_contracts::{Actor, IdempotencyKey, ProductCommandMeta, Project, ProjectId};
    use lilia_storage::SqliteProductStore;

    use super::*;
    use crate::{NewTask, ProductCommand};

    #[test]
    fn only_new_events_are_announced() {
        let store = Arc::new(SqliteProductStore::open_in_memory().unwrap());
        let project = Project::new(ProjectId::new("p-1").unwrap(), "Project").unwrap();
        store.upsert_project(&project).unwrap();
        let service = Arc::new(ProductService::new(store));
        let subscription = service.subscribe(ProductEventSequence::ORIGIN);
        let unseen = || lock(&subscription.signal.state).unseen.take();
        let mut meta =
            ProductCommandMeta::create("command", IdempotencyKey::new("key").unwrap()).unwrap();
        meta.actor = Some(Actor::User);
        let create = ProductCommand::CreateTask(NewTask::new(project.id.clone(), "Task"));

        service.check(&meta, &create).unwrap();
        assert_eq!(unseen(), None);
        service.execute(&meta, &create).unwrap();
        assert_eq!(unseen(), Some(service.cursor().unwrap()));
        assert!(service.execute(&meta, &create).unwrap().duplicate);
        assert_eq!(unseen(), None);
        meta.idempotency_key = IdempotencyKey::new("refused").unwrap();
        let refused = ProductCommand::CreateTask(NewTask::new(project.id, ""));
        assert!(service.execute(&meta, &refused).is_err());
        assert_eq!(unseen(), None);
    }
}
