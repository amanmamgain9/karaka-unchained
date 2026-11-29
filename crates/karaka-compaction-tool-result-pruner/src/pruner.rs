//! [`ToolResultPruner`]: the head and tail of an oversized tool result
//! kept, its middle replaced by a marker, with no model call. (dsh:
//! `ToolResultPruner`, `compaction-tool-result-pruner/src/index.ts:42-183`.)

use std::sync::Arc;

use karaka_compaction::{CompactionEvent, CompactionPrune, ShadowedRange};
use karaka_session::{
    ContentBlock, Extra, Seq, Session, SessionEvent, SurfaceIntent, SurfaceOp, TextBlock,
};
use karaka_token_meter::TokenMeter;

use crate::config::{PRUNE_MARKER, ResolvedConfig, code_point_length};

/// One replacement that landed. (`PrunedEntry`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrunedEntry {
    /// The whole result, now shadowed.
    pub original_seq: Seq,
    /// The pruned result in its place.
    pub replacement_seq: Seq,
    /// The call both answer.
    pub call_id: String,
    /// Text before and after, in Unicode code points.
    pub chars_before: u64,
    pub chars_after: u64,
}

/// One pass over a session. (`PruneResult`.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PruneResult {
    /// The replacements, in surface order.
    pub pruned: Vec<PrunedEntry>,
    /// Code points removed, over all of them.
    pub chars_removed: u64,
}

/// The pruner, with its budgets and the meter that prices what it shadows.
#[derive(Debug)]
pub struct ToolResultPruner {
    config: ResolvedConfig,
    meter: Arc<TokenMeter>,
}

impl ToolResultPruner {
    pub fn new(config: ResolvedConfig, meter: Arc<TokenMeter>) -> Self {
        Self { config, meter }
    }

    pub fn config(&self) -> ResolvedConfig {
        self.config
    }

    /// The text blocks' length in code points; other blocks cost nothing.
    /// (`measureContent`.)
    pub fn measure_content(&self, blocks: &[ContentBlock]) -> u64 {
        blocks
            .iter()
            .map(|block| match block {
                ContentBlock::Text(text) => code_point_length(&text.text),
                _ => 0,
            })
            .sum()
    }

    /// `blocks` with the text's middle replaced by [`PRUNE_MARKER`], keeping
    /// every other block in its place; `None` within the threshold.
    /// (`pruneContent`, `index.ts:77-117`.) Text is cut by code point, so no
    /// surrogate pair is split; a grapheme cluster may be.
    ///
    /// # Panics
    ///
    /// Only if the checked budgets fail to shrink the text, which they can't.
    pub fn prune_content(&self, blocks: &[ContentBlock]) -> Option<Vec<ContentBlock>> {
        let total = self.measure_content(blocks);
        if total <= self.config.threshold_chars {
            return None;
        }
        let removed_start = self.config.head_chars;
        let removed_end = total - self.config.tail_chars;
        let mut pruned = Vec::with_capacity(blocks.len());
        let mut consumed = 0u64;
        let mut marked = false;
        for block in blocks {
            let ContentBlock::Text(text) = block else {
                pruned.push(block.clone());
                continue;
            };
            let points: Vec<char> = text.text.chars().collect();
            let length = points.len() as u64;
            let (start, end) = (consumed, consumed + length);
            let head_end = removed_start.saturating_sub(start).min(length) as usize;
            let tail_start = removed_end.saturating_sub(start).min(length) as usize;
            let intersects = start < removed_end && end > removed_start;
            let marker = if intersects && !marked {
                marked = true;
                PRUNE_MARKER
            } else {
                ""
            };
            let mut kept: String = points[..head_end].iter().collect();
            kept.push_str(marker);
            kept.extend(&points[tail_start..]);
            if !kept.is_empty() {
                pruned.push(ContentBlock::Text(TextBlock {
                    text: kept,
                    extra: text.extra.clone(),
                }));
            }
            consumed = end;
        }
        assert!(
            marked,
            "tool-result prune: failed to locate the removed text span"
        );
        let after = self.measure_content(&pruned);
        assert!(
            after <= self.config.threshold_chars && after < total,
            "tool-result prune: replacement must be smaller and within threshold"
        );
        Some(pruned)
    }

    /// Prunes every over-budget tool result on the surface, as it was when
    /// the pass began. (`pruneSession`, `index.ts:131-181`.)
    ///
    /// Each replacement keeps all of the result's data but its content,
    /// cites the result it shadows, and comes right after a
    /// `compaction/prune` that prices the shadowed result, so the meter's
    /// projections can take its price off without keeping one per node.
    ///
    /// # Errors
    ///
    /// The session refused an event; the replacements before it stay.
    pub fn prune_session(&self, session: &Session) -> Result<PruneResult, String> {
        let events = session.events();
        let candidates: Vec<(Seq, karaka_session::ToolResultData)> = session
            .surface_nodes()
            .into_iter()
            .filter_map(
                |seq| match events.get(seq.0 as usize).map(|entry| &entry.event) {
                    Some(SessionEvent::ToolResult { data, .. }) => Some((seq, data.clone())),
                    _ => None,
                },
            )
            .collect();
        let mut result = PruneResult::default();
        for (seq, data) in candidates {
            let original = &data.message;
            let Some(content) = self.prune_content(&original.content) else {
                continue;
            };
            let chars_before = self.measure_content(&original.content);
            let chars_after = self.measure_content(&content);
            let priced: Vec<serde_json::Value> = original
                .content
                .iter()
                .map(|block| serde_json::to_value(block).expect("a block is JSON"))
                .collect();
            // The shadow price and its replacement, with nothing between.
            session
                .append(
                    CompactionEvent::Prune(CompactionPrune {
                        shadowed_range: ShadowedRange {
                            start: seq,
                            end: seq,
                        },
                        shadowed_seqs: vec![seq],
                        shadowed_token_count: self.meter.estimate_message("tool", &priced),
                        extra: Extra::new(),
                    })
                    .to_event(),
                )
                .map_err(|error| error.to_string())?;
            let mut replaced = data.clone();
            replaced.message.content = content;
            let replacement_seq = session
                .append(SessionEvent::ToolResult {
                    data: replaced,
                    surface: SurfaceIntent {
                        op: SurfaceOp::Replace {
                            start: seq,
                            end: seq,
                        },
                        sources: vec![seq],
                    },
                })
                .map_err(|error| error.to_string())?;
            result.chars_removed += chars_before - chars_after;
            result.pruned.push(PrunedEntry {
                original_seq: seq,
                replacement_seq,
                call_id: data.message.source.call_id.clone(),
                chars_before,
                chars_after,
            });
        }
        Ok(result)
    }
}
