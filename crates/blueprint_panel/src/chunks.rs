//! Cutting file text into chunks exactly as the server does
//! (blueprint-server `src/store.rs`), so catching up can reuse the chunks of
//! a file this machine already has. Both copies test the same vector: if the
//! cut points ever change, they must change in both places together.
//!
//! The cut is content-defined: FastCDC's Gear rolling hash picks a point,
//! which then moves to the end of that line. An edit changes only the chunks
//! around it.

use std::sync::OnceLock;

const MIN_CHUNK: usize = 1024;
const AVG_CHUNK: usize = 4096;
const MAX_CHUNK: usize = 32 * 1024;
const MASK_HARD: u64 = !0u64 << (64 - 14);
const MASK_EASY: u64 = !0u64 << (64 - 10);

fn gear() -> &'static [u64; 256] {
    static GEAR: OnceLock<[u64; 256]> = OnceLock::new();
    GEAR.get_or_init(|| {
        let mut state: u64 = 0x1D0E_C0DE_5EED_2026;
        let mut table = [0u64; 256];
        for entry in &mut table {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            *entry = z ^ (z >> 31);
        }
        table
    })
}

fn next_cut(data: &[u8]) -> usize {
    let len = data.len();
    if len <= MIN_CHUNK {
        return len;
    }
    let gear = gear();
    let limit = len.min(MAX_CHUNK);
    let mut hash = 0u64;
    let mut want_line_end = false;
    for (offset, &byte) in data.iter().enumerate().take(limit).skip(MIN_CHUNK) {
        if !want_line_end {
            hash = (hash << 1).wrapping_add(gear[byte as usize]);
            let mask = if offset < AVG_CHUNK { MASK_HARD } else { MASK_EASY };
            want_line_end = hash & mask == 0;
        }
        if want_line_end && byte == b'\n' {
            return offset + 1;
        }
    }
    if limit == len {
        return len;
    }
    match data[MIN_CHUNK..limit].iter().rposition(|&byte| byte == b'\n') {
        Some(position) => MIN_CHUNK + position + 1,
        None => {
            let mut cut = limit;
            while cut > MIN_CHUNK && data[cut] & 0xC0 == 0x80 {
                cut -= 1;
            }
            cut
        }
    }
}

/// `text` cut into chunks, each whole lines (but for a line longer than the
/// largest chunk).
pub fn chunk_text(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        let end = start + next_cut(&bytes[start..]);
        chunks.push(&text[start..end]);
        start = end;
    }
    chunks
}

/// The name a chunk goes by between the app and the server.
pub fn chunk_name(chunk: &str) -> String {
    blake3::hash(chunk.as_bytes()).to_hex()[..32].to_string()
}

/// One fingerprint for a set of (path, SHA-256) pairs, as the server computes
/// it, to ask "am I up to date?" in one message.
pub fn root<'a>(entries: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut pairs: Vec<(&str, &str)> = entries.into_iter().collect();
    pairs.sort();
    let mut hasher = blake3::Hasher::new();
    for (path, hash) in pairs {
        hasher.update(path.as_bytes());
        hasher.update(&[0]);
        hasher.update(hash.as_bytes());
        hasher.update(b"\n");
    }
    hasher.finalize().to_hex().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_code(lines: usize, seed: u64) -> String {
        let mut state = seed;
        let mut text = String::new();
        for line in 0..lines {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let width = (state >> 58) as usize;
            text.push_str(&format!("    let value_{line} = compute({}, {});{}\n", state % 997, state % 31, " ".repeat(width)));
        }
        text
    }

    #[test]
    fn this_chunker_matches_the_servers() {
        let text = sample_code(2000, 2026);
        let ends: Vec<usize> = chunk_text(&text)
            .iter()
            .scan(0, |at, chunk| {
                *at += chunk.len();
                Some(*at)
            })
            .collect();
        let fingerprint = blake3::hash(format!("{ends:?}").as_bytes()).to_hex()[..16].to_string();
        assert_eq!(fingerprint, "b380f3fbcf134168", "chunk boundaries changed: update both chunkers together");
    }

    #[test]
    fn chunks_cover_the_text_and_end_at_line_ends() {
        for text in [String::new(), "short".to_string(), sample_code(3000, 7), "é".repeat(40_000)] {
            let chunks = chunk_text(&text);
            assert_eq!(chunks.concat(), text);
            if text.contains('\n') {
                assert!(chunks[..chunks.len() - 1].iter().all(|chunk| chunk.ends_with('\n')));
            }
        }
    }

    #[test]
    fn the_root_matches_the_servers_form() {
        // Same pairs, any order, same fingerprint; paths and hashes kept apart.
        assert_eq!(root([("a.py", "1"), ("b.py", "2")]), root([("b.py", "2"), ("a.py", "1")]));
        assert_ne!(root([("ab", "c")]), root([("a", "bc")]));
    }
}
