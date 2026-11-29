//! Tool-pairing balance over a session's surface: whether a cut between
//! two nodes leaves any tool call without its result, so a compacted range
//! never splits a call from its result. Cuts are worked out from tool
//! calls and results in current surface order, not from step markers,
//! since compaction moves positions. (dsh: `compaction/src/tool-pairing.ts`.)
//!
//! dsh keeps each session's balances in a cache, extended as the surface
//! grows and rebuilt when it is replaced. Here they are folded afresh at
//! each call, which gives the same answers, and the same errors, in
//! O(surface).

use karaka_session::{Entry, Seq, Session, SessionEvent};

/// How an event changes the count of calls still open: an assistant
/// message opens each of its tool calls, a tool result closes one.
/// (`eventDelta`.)
fn delta(event: &SessionEvent) -> i64 {
    match event {
        SessionEvent::AssistantMessage { data, .. } => data
            .message
            .content
            .iter()
            .filter(|block| matches!(block, karaka_session::ContentBlock::ToolCall(_)))
            .count() as i64,
        SessionEvent::ToolResult { .. } => -1,
        _ => 0,
    }
}

/// Every cut's balance over `nodes`: a surface of N nodes has N + 1 cuts,
/// the `i`th before node `i`, the last after the tail. `event_at` reads
/// the log by seq.
///
/// # Errors
///
/// A node with no event of its seq, or a result with no open call, in
/// dsh's words.
pub fn cut_balances<'a>(
    nodes: &[Seq],
    event_at: impl Fn(Seq) -> Option<&'a Entry>,
) -> Result<Vec<bool>, String> {
    let mut cuts = Vec::with_capacity(nodes.len() + 1);
    cuts.push(true);
    let mut open: i64 = 0;
    for seq in nodes {
        let Some(entry) = event_at(*seq).filter(|entry| entry.seq == *seq) else {
            return Err(format!(
                "tool-pairing balance: surface seq {seq} has no matching session event (corrupt surface)"
            ));
        };
        open += delta(&entry.event);
        if open < 0 {
            return Err(format!(
                "tool-pairing balance: tool/result at surface seq {seq} has no matching tool-call (corrupt surface)"
            ));
        }
        cuts.push(open == 0);
    }
    Ok(cuts)
}

fn balanced(session: &Session, seq: Seq, offset: usize) -> Result<bool, String> {
    let nodes = session.surface_nodes();
    let events = session.events();
    let cuts = cut_balances(&nodes, |seq| events.get(seq.0 as usize))?;
    nodes
        .iter()
        .position(|node| *node == seq)
        .and_then(|index| cuts.get(index + offset).copied())
        .ok_or_else(|| format!("tool-pairing balance: surface seq {seq} not found"))
}

/// Whether the cut just before the surface node `seq` leaves no call
/// open. (`toolPairingBalancedBefore`.)
///
/// # Errors
///
/// `seq` isn't on the surface, a surface node has no event, or a result
/// has no open call.
pub fn tool_pairing_balanced_before(session: &Session, seq: Seq) -> Result<bool, String> {
    balanced(session, seq, 0)
}

/// Whether the cut just after the surface node `seq` leaves no call open.
/// (`toolPairingBalancedAfter`.)
///
/// # Errors
///
/// As [`tool_pairing_balanced_before`].
pub fn tool_pairing_balanced_after(session: &Session, seq: Seq) -> Result<bool, String> {
    balanced(session, seq, 1)
}
