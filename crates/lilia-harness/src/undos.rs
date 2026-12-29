use lilia_contracts::ConversationId;

use crate::runtime::LiliaHarnessRuntime;
use crate::{HarnessError, StoredUndo};

impl LiliaHarnessRuntime {
    /// The undos of a conversation that can be taken back, the last one at the end. Does not
    /// wait for an undo that is going on.
    pub fn undos(&self, conversation: &ConversationId) -> Result<Vec<StoredUndo>, HarnessError> {
        let checkpoints = self.engine().checkpoint_store();
        if !checkpoints.has_undos(conversation.as_str()) {
            return Ok(Vec::new());
        }
        let bindings = self
            .product_store()
            .list_bindings_for_conversation(conversation)?;
        let session = bindings
            .first()
            .map(|binding| binding.agent_session.as_str());
        let sandbox = self.engine().resolve_workspace_sandbox(session).ok();
        let root = sandbox.as_ref().map(|sandbox| sandbox.root());
        let mut undos = checkpoints.undos(conversation.as_str(), root);
        let Some(session) = session.filter(|_| !undos.is_empty()) else {
            return Ok(undos);
        };
        let persistence = self.engine().persistence();
        if let Some(digest) = persistence.digest(session)? {
            for undo in &mut undos {
                let undone_at = i64::try_from(undo.at_unix_ms).unwrap_or(i64::MAX);
                let mut sent = digest.sent.iter().rev();
                let before = sent.find(|sent| sent.at_ms < undone_at);
                undo.after_turn = before.map(|sent| sent.turn_id.clone());
            }
        }
        Ok(undos)
    }

    /// Whether deleting the conversation also deletes what undoing put away.
    pub fn has_undone_content(&self, conversation: &ConversationId) -> bool {
        self.engine()
            .checkpoint_store()
            .has_undone_content(conversation.as_str())
    }
}
