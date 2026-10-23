//! Client-side mirror of blueprint-server's `crdt.rs` wire format for
//! `text::Operation`. Duplicated rather than shared because blueprint-server
//! is a separate crate/repo with no shared library between the two — see
//! that file's doc comment for why `text::Operation` needs a hand-written
//! bridge at all instead of deriving `Serialize`/`Deserialize` directly.

use std::ops::Range;

use serde::{Deserialize, Serialize};
use text::{EditOperation, Operation, UndoOperation};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireLamport {
    pub value: u32,
    pub replica_id: u16,
}

impl From<clock::Lamport> for WireLamport {
    fn from(timestamp: clock::Lamport) -> Self {
        Self {
            value: timestamp.value,
            replica_id: timestamp.replica_id.as_u16(),
        }
    }
}

impl From<WireLamport> for clock::Lamport {
    fn from(wire: WireLamport) -> Self {
        clock::Lamport {
            value: wire.value,
            replica_id: clock::ReplicaId::new(wire.replica_id),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WireGlobal(pub Vec<u32>);

impl From<&clock::Global> for WireGlobal {
    fn from(global: &clock::Global) -> Self {
        WireGlobal(global.iter().map(|timestamp| timestamp.value).collect())
    }
}

impl From<WireGlobal> for clock::Global {
    fn from(wire: WireGlobal) -> Self {
        let mut global = clock::Global::new();
        for (replica_id, value) in wire.0.into_iter().enumerate() {
            if value > 0 {
                global.observe(clock::Lamport {
                    value,
                    replica_id: clock::ReplicaId::new(replica_id as u16),
                });
            }
        }
        global
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireEditOperation {
    pub timestamp: WireLamport,
    pub version: WireGlobal,
    pub ranges: Vec<(usize, usize)>,
    pub new_text: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireUndoOperation {
    pub timestamp: WireLamport,
    pub version: WireGlobal,
    pub counts: Vec<(WireLamport, u32)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum WireOperation {
    Edit(WireEditOperation),
    Undo(WireUndoOperation),
}

impl From<&Operation> for WireOperation {
    fn from(op: &Operation) -> Self {
        match op {
            Operation::Edit(edit) => WireOperation::Edit(WireEditOperation {
                timestamp: edit.timestamp.into(),
                version: (&edit.version).into(),
                ranges: edit
                    .ranges
                    .iter()
                    .map(|range| (range.start.0, range.end.0))
                    .collect(),
                new_text: edit.new_text.iter().map(|text| text.to_string()).collect(),
            }),
            Operation::Undo(undo) => WireOperation::Undo(WireUndoOperation {
                timestamp: undo.timestamp.into(),
                version: (&undo.version).into(),
                counts: undo
                    .counts
                    .iter()
                    .map(|(timestamp, count)| ((*timestamp).into(), *count))
                    .collect(),
            }),
        }
    }
}

impl From<WireOperation> for Operation {
    fn from(wire: WireOperation) -> Self {
        match wire {
            WireOperation::Edit(edit) => Operation::Edit(EditOperation {
                timestamp: edit.timestamp.into(),
                version: edit.version.into(),
                ranges: edit
                    .ranges
                    .into_iter()
                    .map(|(start, end)| Range {
                        start: text::FullOffset(start),
                        end: text::FullOffset(end),
                    })
                    .collect(),
                new_text: edit.new_text.into_iter().map(|text| text.into()).collect(),
            }),
            WireOperation::Undo(undo) => Operation::Undo(UndoOperation {
                timestamp: undo.timestamp.into(),
                version: undo.version.into(),
                counts: undo
                    .counts
                    .into_iter()
                    .map(|(timestamp, count)| (timestamp.into(), count))
                    .collect(),
            }),
        }
    }
}

/// Converts a plain-text diff between the CRDT buffer's last-known text and
/// the editor's current text into the `(Range<usize>, String)` edits
/// `text::Buffer::edit` expects — a line-level diff rather than "replace
/// everything", so the resulting operation only covers what actually
/// changed and merges cleanly with concurrent edits elsewhere in the file.
pub fn edits_for_diff(old: &str, new: &str) -> Vec<(Range<usize>, String)> {
    use similar::{ChangeTag, TextDiff};

    let diff = TextDiff::from_lines(old, new);
    let mut edits = Vec::new();
    let mut old_offset = 0usize;
    let mut pending_start = 0usize;
    let mut pending_delete_len = 0usize;
    let mut pending_insert = String::new();
    let mut has_pending = false;

    for change in diff.iter_all_changes() {
        let piece = change.as_str().unwrap_or_default();
        match change.tag() {
            ChangeTag::Equal => {
                if has_pending {
                    edits.push((
                        pending_start..pending_start + pending_delete_len,
                        std::mem::take(&mut pending_insert),
                    ));
                    has_pending = false;
                    pending_delete_len = 0;
                }
                old_offset += piece.len();
            }
            ChangeTag::Delete => {
                if !has_pending {
                    pending_start = old_offset;
                    has_pending = true;
                }
                pending_delete_len += piece.len();
                old_offset += piece.len();
            }
            ChangeTag::Insert => {
                if !has_pending {
                    pending_start = old_offset;
                    has_pending = true;
                }
                pending_insert.push_str(piece);
            }
        }
    }
    if has_pending {
        edits.push((
            pending_start..pending_start + pending_delete_len,
            pending_insert,
        ));
    }
    edits
}
