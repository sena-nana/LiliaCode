pub mod composer;
pub mod interactions;
pub mod live;
pub mod overlays;
pub mod session;
pub mod timeline;
pub mod usage;

use lilia_harness::LiliaMode;
use nana_ui::runtime::view::Store;

pub use composer::*;
pub use interactions::*;
pub use live::*;
pub use overlays::*;
pub use session::*;
pub use timeline::*;
pub use usage::*;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ConversationStore {
    pub composer: ComposerStore,
    pub timeline: TimelineStore,
    pub live: LiveStreamStore,
    pub interactions: InteractionsStore,
    pub overlays: ConversationOverlaysStore,
    pub session: SessionStore,
}

impl ConversationStore {
    pub fn initial(mode: LiliaMode) -> Self {
        Self {
            composer: ComposerStore::initial(mode),
            timeline: TimelineStore::initial(),
            live: LiveStreamStore::initial(),
            interactions: InteractionsStore::initial(),
            overlays: ConversationOverlaysStore::initial(),
            session: SessionStore::initial(),
        }
    }
}
