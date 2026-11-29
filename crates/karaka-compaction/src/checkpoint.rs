//! The source of a compaction's replacement user message, and the
//! predicate that knows it. (dsh: `compaction/src/checkpoint.ts`.)

use karaka_session::UserSource;
use serde_json::{Map, Value};

use crate::CompactionId;

/// The kind every checkpoint source has.
pub const CHECKPOINT_KIND: &str = "compact-checkpoint";

/// A checkpoint's source: `{ kind: "compact-checkpoint", compactionId,
/// sourceCommandId? }`. (`CompactionCheckpointSource`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointSource {
    pub compaction_id: CompactionId,
    pub source_command_id: Option<String>,
}

/// The source a compaction's replacement message carries, correlated with
/// the compaction. (`compactCheckpointSource`.)
pub fn compact_checkpoint_source(
    compaction_id: &CompactionId,
    source_command_id: Option<&str>,
) -> UserSource {
    let mut source = Map::new();
    source.insert("kind".into(), CHECKPOINT_KIND.into());
    source.insert("compactionId".into(), compaction_id.as_str().into());
    if let Some(command) = source_command_id {
        source.insert("sourceCommandId".into(), command.into());
    }
    UserSource::Other(Value::Object(source))
}

/// Whether a stored user message's source is a compaction checkpoint.
/// (`isCompactCheckpointSource`, which reads the kind alone.)
pub fn is_compact_checkpoint_source(source: &UserSource) -> bool {
    matches!(source, UserSource::Other(value) if value.get("kind").and_then(Value::as_str) == Some(CHECKPOINT_KIND))
}

/// A checkpoint source's correlation, when `source` is one that names its
/// compaction.
pub fn checkpoint_of(source: &UserSource) -> Option<CheckpointSource> {
    if !is_compact_checkpoint_source(source) {
        return None;
    }
    let UserSource::Other(value) = source else {
        return None;
    };
    Some(CheckpointSource {
        compaction_id: CompactionId::new(value.get("compactionId")?.as_str()?),
        source_command_id: value
            .get("sourceCommandId")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}
