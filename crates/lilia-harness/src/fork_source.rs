use lilia_contracts::ConversationId;

use crate::HarnessError;
use crate::runtime::LiliaHarnessRuntime;

impl LiliaHarnessRuntime {
    /// The last turn that a fork copied and still shows. `None` if it copied none, if those were
    /// summarized or regenerated since, or if the log does not say when its messages were sent.
    pub fn last_copied_turn(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Option<String>, HarnessError> {
        let store = self.product_store();
        let conversation = store.get_conversation(conversation_id)?;
        if conversation.forked_from.is_none() {
            return Ok(None);
        }
        let bindings = store.list_bindings_for_conversation(conversation_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(None);
        };
        let persistence = self.engine().persistence();
        let Some(digest) = persistence.digest(binding.agent_session.as_str())? else {
            return Ok(None);
        };
        if digest.sent.iter().any(|(_, at_ms)| *at_ms == 0) {
            return Ok(None);
        }
        // What was copied is older than the fork.
        let mut sent = digest.sent.iter().rev();
        let copied = sent.find(|(_, at_ms)| *at_ms < conversation.created_at);
        Ok(copied.map(|(turn_id, _)| turn_id.clone()))
    }
}
