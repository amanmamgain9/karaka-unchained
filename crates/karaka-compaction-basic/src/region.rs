//! Which range to compact, and the one transaction that compacts it.
//! (dsh: `compaction-basic/src/region.ts`.)
//!
//! # The transaction
//!
//! `compaction/start` is appended right after the checks, with nothing
//! awaited between, so the open marker is the session's compaction lock.
//! Then the span is priced, summarized and checked, and, if all holds, the
//! summary event and the checkpoint that replaces the span are appended,
//! then `compaction/end`. Every failure after the start makes one attempt
//! at `compaction/end` with its error; a close that fails leaves the start
//! open, to be found.
//!
//! Only dsh's automatic form is here: owned by the open turn, and refused
//! if anything on the surface changed while the summary was made. The
//! manual form, a bracket of its own while the agent is idle, comes with
//! `/compact`.

use std::sync::Arc;

use karaka_agent::{Agent, Cancellation};
use karaka_compaction::{
    CompactionEnd, CompactionError, CompactionEvent, CompactionId, CompactionResult,
    CompactionStart, CompactionSummary, ManualCompactionError, ManualCompactionErrorCode,
    ShadowedRange, SummaryError, compact_checkpoint_source, tool_pairing_balanced_after,
    tool_pairing_balanced_before,
};
use karaka_session::{
    Entry, Extra, Seq, Session, SessionEvent, SurfaceIntent, SurfaceOp, UserMessage, UserRole,
};
use karaka_token_meter::{TokenMeasurement, TokenSurfaceNode};

use crate::engine::BasicCompactionEngine;
use crate::summarizer::{SummarizationInput, SummaryCall, SummaryResult, frame_summary};
use crate::uuid::random_uuid;

/// The range to compact next: from the first node after a system prompt
/// at node 0 (or node 0 when there is none), up to the recent tail of at
/// least `retain_tokens`, never splitting a tool call from its result.
/// `None` when nothing before that tail can go. (`selectCompactableRange`,
/// `region.ts:117-151`.)
///
/// # Errors
///
/// `measurement` isn't the session's current surface, or the surface is
/// corrupt.
pub fn select_compactable_range(
    session: &Session,
    measurement: &TokenMeasurement,
    retain_tokens: u64,
) -> Result<Option<(Seq, Seq)>, String> {
    let priced = &measurement.nodes;
    if priced.is_empty() {
        return Ok(None);
    }
    let nodes = session.surface_nodes();
    if nodes.len() != priced.len() || nodes.iter().zip(priced).any(|(seq, node)| *seq != node.seq) {
        return Err(
            "compaction: token-meter surface does not match the current session surface".into(),
        );
    }
    let events = session.events();
    let first = usize::from(system_head(&events, nodes[0]));

    let mut accumulated = 0;
    let mut keep_from = priced.len();
    for index in (0..priced.len()).rev() {
        accumulated += priced[index].tokens;
        keep_from = index;
        if accumulated >= retain_tokens {
            break;
        }
    }
    if keep_from <= first {
        return Ok(None);
    }
    while keep_from > first {
        if tool_pairing_balanced_before(session, nodes[keep_from])? {
            break;
        }
        keep_from -= 1;
    }
    if keep_from <= first {
        return Ok(None);
    }
    Ok(Some((nodes[first], nodes[keep_from - 1])))
}

/// Whether the event at `seq` is a system prompt. (`systemHead`,
/// `region.ts:99-106`.)
fn system_head(events: &[Entry], seq: Seq) -> bool {
    matches!(
        events.get(seq.0 as usize).map(|entry| &entry.event),
        Some(SessionEvent::SystemMessage { .. })
    )
}

/// The lock and turn facts a compaction starts from.
/// (`CompactionEntryState`.)
struct EntryState {
    open_turn: Option<u64>,
    /// The latest `compaction/start` with no `compaction/end` after it.
    unmatched_start: Option<Seq>,
    /// The latest `session/end-seed`.
    latest_end_seed: Option<Seq>,
}

/// Reads [`EntryState`] from the log's end back. (`inspectCompactionEntryState`,
/// `region.ts:566-600`.)
fn entry_state(events: &[Entry]) -> EntryState {
    let mut open_turn = None;
    let mut turn_known = false;
    let mut unmatched_start = None;
    let mut compaction_known = false;
    let mut latest_end_seed = None;
    for entry in events.iter().rev() {
        let kind = entry.event.event_type();
        if latest_end_seed.is_none() && kind == "session/end-seed" {
            latest_end_seed = Some(entry.seq);
        }
        if !compaction_known {
            if kind == karaka_compaction::START {
                unmatched_start = Some(entry.seq);
                compaction_known = true;
            } else if kind == karaka_compaction::END {
                compaction_known = true;
            }
        }
        if !turn_known {
            match &entry.event {
                SessionEvent::TurnStart(start) => {
                    open_turn = Some(start.turn);
                    turn_known = true;
                }
                SessionEvent::TurnEnd(_) => turn_known = true,
                _ => {}
            }
        }
        if turn_known && compaction_known && latest_end_seed.is_some() {
            break;
        }
    }
    EntryState {
        open_turn,
        unmatched_start,
        latest_end_seed,
    }
}

/// Refuses an open `compaction/start`, unless a later `session/end-seed`
/// shows it belongs to an earlier life of the session.
/// (`assertCompactionInactive`, `region.ts:308-320`.)
fn check_inactive(state: &EntryState, stage: &str) -> Result<(), ManualCompactionError> {
    match (state.unmatched_start, state.latest_end_seed) {
        (None, _) => Ok(()),
        (Some(start), Some(seed)) if seed > start => Ok(()),
        _ => Err(ManualCompactionError::new(
            ManualCompactionErrorCode::Busy,
            format!(
                "{stage}: compaction already in progress; the session compaction lock is already active"
            ),
        )),
    }
}

/// [`check_inactive`] on `session` as it is now. (`assertNoActiveCompaction`,
/// `region.ts:327-334`.)
pub(crate) fn assert_no_active_compaction(
    session: &Session,
    stage: &str,
) -> Result<(), ManualCompactionError> {
    check_inactive(&entry_state(&session.events()), stage)
}

/// A checked span of the surface. (`SurfaceSelection`.)
#[derive(Clone, Debug)]
struct Selection {
    start: Seq,
    end: Seq,
    start_index: usize,
    end_index: usize,
    shadowed: Vec<Seq>,
}

/// The span from `start` to `end`, if both are on the surface, in order,
/// and balanced. (`validateSurfaceRegion`, `region.ts:337-358`.)
fn validate_surface_region(session: &Session, start: Seq, end: Seq) -> Result<Selection, String> {
    let nodes = session.surface_nodes();
    let position = |seq: Seq| nodes.iter().position(|node| *node == seq);
    let start_index = position(start)
        .ok_or_else(|| format!("compactRegion: start seq {start} not found in surface"))?;
    let end_index = position(end)
        .ok_or_else(|| format!("compactRegion: end seq {end} not found in surface"))?;
    if start_index > end_index {
        return Err(format!(
            "compactRegion: start seq {start} (position {start_index}) is after end seq {end} (position {end_index}) on the surface"
        ));
    }
    if !tool_pairing_balanced_before(session, nodes[start_index])? {
        return Err(format!(
            "compactRegion: start seq {start} is not a balanced boundary (would split a step's tool-call/result pair)"
        ));
    }
    if !tool_pairing_balanced_after(session, nodes[end_index])? {
        return Err(format!(
            "compactRegion: end seq {end} is not a balanced boundary (would split a step, or the step is still open)"
        ));
    }
    Ok(Selection {
        start,
        end,
        start_index,
        end_index,
        shadowed: nodes[start_index..=end_index].to_vec(),
    })
}

/// A span with its priced snapshot and the input built from it.
/// (`PreparedCompaction`.)
struct Prepared {
    selection: Selection,
    measured: Vec<TokenSurfaceNode>,
    /// The span's heuristic price, which the summary event states.
    shadowed_token_count: u64,
    /// The span's route price, which the summary must come in under.
    shadowed_route_tokens: u64,
    input: SummarizationInput,
}

impl BasicCompactionEngine {
    /// Compacts the span from `start` to `end`, in the open turn.
    /// (`compactSurfaceRegion`, `region.ts:173-273`, with the owner
    /// `current-turn` and whole-surface stability.)
    pub(crate) async fn compact_surface_region(
        &self,
        session: &Session,
        start: Seq,
        end: Seq,
        agent: &Arc<dyn Agent>,
        cancel: Option<&Cancellation>,
    ) -> Result<CompactionResult, CompactionError> {
        let selection =
            validate_surface_region(session, start, end).map_err(CompactionError::Failed)?;
        let state = entry_state(&session.events());
        check_inactive(&state, "compaction")?;
        let Some(owner) = state.open_turn else {
            return Err(CompactionError::Failed(
                "compactRegion: no open turn — automatic compaction events must be enclosed in a turn"
                    .into(),
            ));
        };
        let id = CompactionId::new(random_uuid());
        let lifecycle = |error: Option<String>| {
            CompactionEvent::End(CompactionEnd {
                compaction_id: id.clone(),
                source_command_id: None,
                turn: Some(owner),
                error,
                extra: Extra::new(),
            })
        };
        let start_seq = session
            .append(
                CompactionEvent::Start(CompactionStart {
                    compaction_id: id.clone(),
                    source_command_id: None,
                    turn: Some(owner),
                    extra: Extra::new(),
                })
                .to_event(),
            )
            .map_err(|error| CompactionError::Failed(error.to_string()))?;

        match self
            .run_transaction(session, selection, agent, &id, start_seq, cancel)
            .await
        {
            Ok(pending) => {
                // Closing after the body: a failure here leaves the start
                // open, with no second close.
                let end_seq = session
                    .append(lifecycle(None).to_event())
                    .map_err(|error| CompactionError::Failed(error.to_string()))?;
                Ok(CompactionResult { end_seq, ..pending })
            }
            Err(error) => {
                let message = error.to_string();
                session
                    .append(lifecycle(Some(message)).to_event())
                    .map_err(|close| CompactionError::Failed(close.to_string()))?;
                Err(error)
            }
        }
    }

    /// Everything between the two markers: the summary, its checks, and
    /// the body. Its result has no end seq yet.
    async fn run_transaction(
        &self,
        session: &Session,
        selection: Selection,
        agent: &Arc<dyn Agent>,
        id: &CompactionId,
        start_seq: Seq,
        cancel: Option<&Cancellation>,
    ) -> Result<CompactionResult, CompactionError> {
        let mut prepared = self.prepare(session, selection)?;
        // (`summarizeCompaction`, `region.ts:387-428`.)
        let summarized = loop {
            if cancel.is_some_and(Cancellation::is_cancelled) {
                return Err(failed(crate::summarizer::SummarizeError::aborted()));
            }
            match self
                .summarize(&prepared.input, agent, session, cancel)
                .await
            {
                Ok(result) => break result,
                Err(error) => {
                    if cancel.is_some_and(Cancellation::is_cancelled) {
                        return Err(failed(error));
                    }
                    self.assert_surface_unchanged(session, &prepared)?;
                    let recovered = self.hooks.recover(&SummaryError {
                        session: session.id(),
                        source_event_seqs: &prepared.selection.shadowed,
                        error: &error,
                        cancel,
                    });
                    if !recovered {
                        return Err(failed(error));
                    }
                    let selection = validate_surface_region(
                        session,
                        prepared.selection.start,
                        prepared.selection.end,
                    )
                    .map_err(CompactionError::Failed)?;
                    prepared = self.prepare(session, selection)?;
                }
            }
        };
        let content = frame_summary(&summarized.summary);
        let content_json: Vec<serde_json::Value> = content
            .iter()
            .map(|block| serde_json::to_value(block).expect("a block is JSON"))
            .collect();
        // The checkpoint is text, so its heuristic price is its route
        // price: does the replacement lower the next request's pressure?
        let framed = self.meter.estimate_message("user", &content_json);
        if framed >= prepared.shadowed_route_tokens {
            return Err(CompactionError::Failed(format!(
                "summary is not smaller than the shadowed content ({framed} estimated framed tokens >= {})",
                prepared.shadowed_route_tokens
            )));
        }
        self.assert_surface_unchanged(session, &prepared)?;
        self.commit(session, id, start_seq, &prepared, summarized, content)
    }

    /// The span priced, checked against the selection, and its input.
    /// (`prepareCompaction`, `region.ts:361-385`.)
    fn prepare(
        &self,
        session: &Session,
        selection: Selection,
    ) -> Result<Prepared, CompactionError> {
        let measurement = self.measure(session)?;
        let measured = measurement
            .nodes
            .get(selection.start_index..=selection.end_index)
            .map(<[TokenSurfaceNode]>::to_vec)
            .unwrap_or_default();
        if measured.len() != selection.shadowed.len()
            || measured
                .iter()
                .zip(&selection.shadowed)
                .any(|(node, seq)| node.seq != *seq)
        {
            return Err(CompactionError::Failed(
                "compaction: selected surface changed before summarization began".into(),
            ));
        }
        let input = summarization_input(session, &selection.shadowed);
        Ok(Prepared {
            shadowed_token_count: measured.iter().map(|node| node.heuristic_tokens).sum(),
            shadowed_route_tokens: measured.iter().map(|node| node.tokens).sum(),
            measured: measurement.nodes,
            selection,
            input,
        })
    }

    /// Refuses a summary made against a surface that has changed since.
    /// (`assertWholeSurfaceUnchanged`, `region.ts:431-440`.)
    fn assert_surface_unchanged(
        &self,
        session: &Session,
        prepared: &Prepared,
    ) -> Result<(), CompactionError> {
        if self.measure(session)?.nodes != prepared.measured {
            return Err(CompactionError::Failed(
                "compaction: session surface changed during summarization".into(),
            ));
        }
        Ok(())
    }

    /// The summary event and the checkpoint, with nothing awaited between.
    /// (`commitCompactionBody`, `region.ts:471-525`.)
    fn commit(
        &self,
        session: &Session,
        id: &CompactionId,
        start_seq: Seq,
        prepared: &Prepared,
        summarized: SummaryResult,
        content: Vec<karaka_session::ContentBlock>,
    ) -> Result<CompactionResult, CompactionError> {
        let selection = &prepared.selection;
        let (raw_output, llm_stream_call) = match summarized.call {
            SummaryCall::Model { raw_output } => (Some(raw_output), true),
            SummaryCall::Other { raw_output } => (raw_output, false),
        };
        let shadowed_range = ShadowedRange {
            start: selection.start,
            end: selection.end,
        };
        let summary_event = CompactionEvent::Summary(Box::new(CompactionSummary {
            compaction_id: id.clone(),
            source_command_id: None,
            summary: summarized.summary.clone(),
            raw_output,
            llm_stream_call,
            shadowed_range,
            shadowed_seqs: selection.shadowed.clone(),
            shadowed_token_count: prepared.shadowed_token_count,
            provider: summarized.provider,
            model: summarized.model,
            max_tokens: summarized.max_tokens,
            usage: summarized.usage,
            extra: Extra::new(),
        }));
        let failed_append =
            |error: karaka_session::LogError| CompactionError::Failed(error.to_string());
        let summary_seq = session
            .append(summary_event.to_event())
            .map_err(failed_append)?;
        let checkpoint = UserMessage {
            id: random_uuid(),
            role: UserRole::User,
            content,
            source: compact_checkpoint_source(id, None),
            extra: Extra::new(),
        };
        let mut sources = vec![start_seq, summary_seq];
        sources.extend(&selection.shadowed);
        session
            .append(SessionEvent::UserMessage {
                message: checkpoint,
                surface: SurfaceIntent {
                    op: SurfaceOp::Replace {
                        start: selection.start,
                        end: selection.end,
                    },
                    sources,
                },
            })
            .map_err(failed_append)?;
        Ok(CompactionResult {
            compaction_id: id.clone(),
            source_command_id: None,
            start_seq,
            summary_seq,
            // Filled in once `compaction/end` lands.
            end_seq: Seq(0),
            summary: summarized.summary,
            shadowed_range,
            shadowed_seqs: selection.shadowed.clone(),
            shadowed_token_count: prepared.shadowed_token_count,
        })
    }
}

/// A summarizer's failure, as the transaction reports it.
fn failed(error: crate::summarizer::SummarizeError) -> CompactionError {
    CompactionError::Failed(error.message)
}

/// The prefix the last request had for the span: the system prompt at
/// node 0, the header's tools, then the span's messages.
/// (`buildSummarizationInput`, `region.ts:544-563`.)
fn summarization_input(session: &Session, shadowed: &[Seq]) -> SummarizationInput {
    let events = session.events();
    let nodes = session.surface_nodes();
    let mut replayed: Vec<Seq> = Vec::with_capacity(shadowed.len() + 1);
    if let Some(&head) = nodes.first()
        && system_head(&events, head)
        && shadowed.first() != Some(&head)
    {
        replayed.push(head);
    }
    replayed.extend(shadowed);
    SummarizationInput {
        tools: session.request_header().and_then(|header| header.tools),
        history: session.history_of(&replayed),
    }
}
