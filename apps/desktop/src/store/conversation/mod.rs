pub mod composer;
pub mod editor_files;
pub mod interactions;
pub mod live;
pub mod overlays;
pub mod replacement;
pub mod session;
pub mod timeline;
pub mod turn_results;
pub mod undos;
pub mod usage;
pub mod workplace;

use lilia_harness::LiliaMode;
use nana_ui::runtime::view::Store;

pub use composer::*;
pub use editor_files::*;
pub use interactions::*;
pub use live::*;
pub use overlays::*;
pub use replacement::*;
pub use session::*;
pub use timeline::*;
pub use turn_results::*;
pub use undos::*;
pub use usage::*;
pub use workplace::*;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ConversationStore {
    pub composer: ComposerStore,
    pub timeline: TimelineStore,
    pub turn_results: TurnResults,
    pub undos: ConversationUndos,
    pub live: LiveStreamStore,
    pub interactions: InteractionsStore,
    pub overlays: ConversationOverlaysStore,
    pub session: SessionStore,
    pub workplace: WorkplaceStore,
}

impl ConversationStore {
    pub fn initial(mode: LiliaMode) -> Self {
        Self {
            composer: ComposerStore::initial(mode),
            timeline: TimelineStore::initial(),
            turn_results: TurnResults::new(),
            undos: ConversationUndos::default(),
            live: LiveStreamStore::initial(),
            interactions: InteractionsStore::initial(),
            overlays: ConversationOverlaysStore::initial(),
            session: SessionStore::initial(),
            workplace: WorkplaceStore::new(&Default::default(), false),
        }
    }
}
