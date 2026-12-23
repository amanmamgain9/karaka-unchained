//! The photos a session's next requests carry, for whoever admits a prompt
//! to count against a chat's limits. (Karaka's own: dsh takes old images out
//! as a request grows, `compaction-image-offload`, and counts none here.)

use std::collections::HashMap;

use karaka_attachment::ImageRef;
use karaka_model::Block;

use crate::data::{InboxTarget, SpliceOutcome};
use crate::event::{Entry, SessionEvent};
use crate::log::SessionLog;
use crate::message::UserMessage;

impl SessionLog {
    /// The photos in the history the model sees, then those in messages
    /// waiting to join it, one per block. A photo a compaction replaced, or
    /// one marked offloaded, isn't here: no request carries it any more.
    pub fn images(&self) -> Vec<ImageRef> {
        let logged = self.messages().into_iter().flat_map(|m| m.content);
        let waiting = waiting(self.events()).into_iter().flat_map(|m| m.blocks());
        logged
            .chain(waiting)
            .filter_map(|block| match block {
                Block::Image(image) => Some(image.reference),
                _ => None,
            })
            .collect()
    }
}

/// The messages queued in the agent's inbox, or taken from it by a step that
/// hasn't logged them yet: a compaction may run in between. A turn that ends
/// without logging what it took has dropped it.
fn waiting(entries: &[Entry]) -> Vec<&UserMessage> {
    let mut queued: HashMap<InboxTarget, Vec<&UserMessage>> = HashMap::new();
    let mut taken: Vec<&UserMessage> = Vec::new();
    for entry in entries {
        match &entry.event {
            SessionEvent::InboxSpliced(splice) => {
                let list = queued.entry(splice.target).or_default();
                // The agent refuses to open on a splice that doesn't fit, so
                // clamping only avoids a panic.
                let start = (splice.start as usize).min(list.len());
                let removed = splice.removed_count.unwrap_or(0) as usize;
                let end = start.saturating_add(removed).min(list.len());
                let removed = list.splice(start..end, &splice.inserted);
                if splice.outcome != Some(SpliceOutcome::Canceled) {
                    taken.extend(removed);
                }
            }
            SessionEvent::UserMessage { message, .. } => {
                taken.retain(|waiting| waiting.id != message.id);
            }
            SessionEvent::TurnEnd(_) => taken.clear(),
            _ => {}
        }
    }
    taken.extend(queued.into_values().flatten());
    taken
}
