//! Sending only what changed in a file instead of the whole file. The same
//! format as the server's `patch.rs`: line operations over the version the
//! patch was made from, named by SHA-256 so whoever applies it can tell for
//! certain whether their copy is the right starting point.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PatchOp {
    Keep { k: usize },
    Delete { d: usize },
    Insert { i: String },
}

/// Files smaller than this always go whole: a patch saves next to nothing.
pub const MIN_PATCH_FILE_BYTES: usize = 1024;

pub fn content_hash(content: &str) -> String {
    Sha256::digest(content.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The line operations that turn `old` into `new`.
pub fn diff(old: &str, new: &str) -> Vec<PatchOp> {
    use similar::{ChangeTag, TextDiff};
    let mut ops: Vec<PatchOp> = Vec::new();
    for change in TextDiff::from_lines(old, new).iter_all_changes() {
        match (change.tag(), ops.last_mut()) {
            (ChangeTag::Equal, Some(PatchOp::Keep { k })) => *k += 1,
            (ChangeTag::Equal, _) => ops.push(PatchOp::Keep { k: 1 }),
            (ChangeTag::Delete, Some(PatchOp::Delete { d })) => *d += 1,
            (ChangeTag::Delete, _) => ops.push(PatchOp::Delete { d: 1 }),
            (ChangeTag::Insert, Some(PatchOp::Insert { i })) => i.push_str(change.value()),
            (ChangeTag::Insert, _) => ops.push(PatchOp::Insert { i: change.value().to_string() }),
        }
    }
    ops
}

/// `base` with `ops` applied, or `None` when they don't fit it.
pub fn apply(base: &str, ops: &[PatchOp]) -> Option<String> {
    let lines: Vec<&str> = base.split_inclusive('\n').collect();
    let mut at = 0usize;
    let mut out = String::with_capacity(base.len());
    for op in ops {
        match op {
            PatchOp::Keep { k } => {
                let end = at.checked_add(*k).filter(|end| *end <= lines.len())?;
                lines[at..end].iter().for_each(|line| out.push_str(line));
                at = end;
            }
            PatchOp::Delete { d } => {
                at = at.checked_add(*d).filter(|end| *end <= lines.len())?;
            }
            PatchOp::Insert { i } => out.push_str(i),
        }
    }
    (at == lines.len()).then_some(out)
}

/// The text a patch adds, for checking it holds no keys before it leaves.
pub fn inserted_text(ops: &[PatchOp]) -> String {
    ops.iter()
        .filter_map(|op| match op {
            PatchOp::Insert { i } => Some(i.as_str()),
            _ => None,
        })
        .collect()
}

/// A patch from `old` to `new` when it's worth sending instead of the whole
/// file: the file is big enough and the patch is well under half its size.
pub fn worthwhile_patch(old: &str, new: &str) -> Option<Vec<PatchOp>> {
    if new.len() < MIN_PATCH_FILE_BYTES {
        return None;
    }
    let ops = diff(old, new);
    let size: usize = ops
        .iter()
        .map(|op| match op {
            PatchOp::Insert { i } => i.len() + 10,
            _ => 12,
        })
        .sum();
    (size * 2 < new.len()).then_some(ops)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_patch_rebuilds_the_new_version_exactly() {
        for (old, new) in [
            ("", "a\nb\n"),
            ("a\nb\n", ""),
            ("a\nb\nc\n", "a\nB\nc\nd\n"),
            ("no newline at end", "no newline at end\nnow there is\n"),
            ("x\ny", "x\nz"),
            ("héllo\nwörld\n", "héllo\nthere\nwörld\n"),
        ] {
            assert_eq!(apply(old, &diff(old, new)).as_deref(), Some(new), "{old:?} -> {new:?}");
        }
    }

    #[test]
    fn a_patch_for_another_version_is_refused() {
        let ops = diff("a\nb\nc\n", "a\nc\n");
        assert_eq!(apply("a\n", &ops), None);
        assert_eq!(apply("a\nb\nc\nd\n", &ops), None);
    }

    #[test]
    fn small_files_and_rewrites_go_whole() {
        assert!(worthwhile_patch("a\n", "b\n").is_none());
        let old: String = (0..200).map(|n| format!("line {n}\n")).collect();
        let rewritten: String = (0..200).map(|n| format!("other {n}\n")).collect();
        assert!(worthwhile_patch(&old, &rewritten).is_none());
        let one_line = old.replace("line 100\n", "line one hundred\n");
        assert!(worthwhile_patch(&old, &one_line).is_some());
    }

    #[test]
    fn the_wire_form_matches_the_server() {
        let ops = vec![PatchOp::Keep { k: 2 }, PatchOp::Delete { d: 1 }, PatchOp::Insert { i: "x\n".into() }];
        assert_eq!(serde_json::to_string(&ops).unwrap(), r#"[{"k":2},{"d":1},{"i":"x\n"}]"#);
    }
}
