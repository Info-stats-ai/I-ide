//! The breaking-change radar: when a teammate's version of a file changes or
//! removes a function, find the places in this person's own code that call
//! it, so they (and their AIs) can update those calls before anything breaks.
//!
//! Line-based and language-agnostic, like the rest of the panel's outlines:
//! it reads function definitions in Python, Rust, JavaScript/TypeScript and
//! Go, compares their signatures, and looks for calls in files that refer to
//! the changed file (by module name or by a type it defines), so a common
//! name like `add` in an unrelated file isn't reported.

use std::collections::{BTreeMap, BTreeSet};

/// A function whose signature changed (`new` is `Some`) or that went away.
#[derive(Debug, Clone, PartialEq)]
pub struct SignatureChange {
    pub name: String,
    pub old: String,
    pub new: Option<String>,
}

/// One line in this person's code that calls a changed function.
#[derive(Debug, Clone, PartialEq)]
pub struct CallSite {
    pub path: String,
    pub line: usize,
    pub text: String,
}

const FUNCTION_KEYWORDS: &[&str] = &[
    "async def ",
    "def ",
    "pub(crate) async fn ",
    "pub(crate) fn ",
    "pub async fn ",
    "pub fn ",
    "async fn ",
    "fn ",
    "export default async function ",
    "export default function ",
    "export async function ",
    "export function ",
    "async function ",
    "function ",
    "func ",
];

const TYPE_KEYWORDS: &[&str] = &[
    "class ",
    "export class ",
    "export default class ",
    "pub struct ",
    "struct ",
    "pub enum ",
    "enum ",
    "pub trait ",
    "trait ",
    "export interface ",
    "interface ",
    "type ",
];

/// File types worth searching for calls.
pub const SOURCE_EXTENSIONS: &[&str] = &[
    "py", "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "go", "java", "kt", "rb", "php", "cs", "swift", "c", "cc", "cpp",
    "h", "hpp", "scala",
];

fn is_identifier_char(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

fn collapse_whitespace(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.replace("( ", "(").replace(" )", ")").replace(",)", ")")
}

/// One function definition: its name, signature and 1-based line.
#[derive(Debug, Clone, PartialEq)]
pub struct Definition {
    pub name: String,
    pub signature: String,
    pub line: usize,
}

/// Every function a file defines, in order, with its signature: the name, the
/// parameters and any return type, whitespace normalized.
pub fn definitions(content: &str) -> Vec<Definition> {
    let lines: Vec<&str> = content.lines().collect();
    let mut found = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let Some(mut rest) = FUNCTION_KEYWORDS.iter().find_map(|keyword| trimmed.strip_prefix(keyword)) else {
            continue;
        };
        // Go methods: `func (c *Cart) Total() int`.
        if rest.starts_with('(') {
            let Some(close) = rest.find(')') else { continue };
            rest = rest[close + 1..].trim_start();
        }
        let name: String = rest.chars().take_while(|c| is_identifier_char(*c)).collect();
        if name.is_empty() || (name.starts_with("__") && name.ends_with("__")) {
            continue;
        }
        // The signature can run over several lines: read from the name until
        // the parentheses close, then the return type up to the body (`:` in
        // Python, `{` or `=` elsewhere, `where` in Rust).
        let following = lines[index + 1..].iter().take(30).copied();
        let mut text = String::new();
        let mut depth = 0i32;
        let mut opened = false;
        let mut tail = None;
        'read: for piece in std::iter::once(rest).chain(following) {
            for (offset, character) in piece.char_indices() {
                text.push(character);
                match character {
                    '(' => {
                        depth += 1;
                        opened = true;
                    }
                    ')' => depth -= 1,
                    _ => {}
                }
                if opened && depth == 0 {
                    tail = Some(&piece[offset + character.len_utf8()..]);
                    break 'read;
                }
            }
            text.push(' ');
        }
        let Some(tail) = tail else { continue };
        let tail = tail.trim().split(['{', '=']).next().unwrap_or("").trim();
        let tail = tail.strip_suffix(':').unwrap_or(tail).trim();
        let tail = tail.split(" where ").next().unwrap_or("").trim();
        let signature = collapse_whitespace(&text);
        let signature = match tail {
            "" => signature,
            // TypeScript: `(items: Item[]): number`.
            tail if tail.starts_with(':') => format!("{signature}{}", collapse_whitespace(tail)),
            tail => format!("{signature} {}", collapse_whitespace(tail)),
        };
        found.push(Definition { name, signature, line: index + 1 });
    }
    found
}

/// Every function a file defines, by name, with its signatures. A name
/// defined more than once (methods of different classes) keeps every one.
pub fn signatures(content: &str) -> BTreeMap<String, BTreeSet<String>> {
    let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for definition in definitions(content) {
        found.entry(definition.name).or_default().insert(definition.signature);
    }
    found
}

/// The types a file defines with their 1-based lines: `class Cart`.
pub fn type_definitions(content: &str) -> Vec<Definition> {
    content
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let trimmed = line.trim_start();
            let (keyword, rest) = TYPE_KEYWORDS.iter().find_map(|keyword| Some((*keyword, trimmed.strip_prefix(keyword)?)))?;
            let name: String = rest.chars().take_while(|c| is_identifier_char(*c)).collect();
            (name.len() > 1).then(|| Definition {
                signature: format!("{}{name}", keyword.trim_start_matches("export default ").trim_start_matches("export ")),
                name,
                line: index + 1,
            })
        })
        .collect()
}

pub(crate) fn contains_word_in(text: &str, word: &str) -> bool {
    contains_word(text, word)
}

/// The types a file defines, which code using it usually names.
pub fn type_names(content: &str) -> BTreeSet<String> {
    content
        .lines()
        .filter_map(|line| {
            let rest = TYPE_KEYWORDS.iter().find_map(|keyword| line.trim_start().strip_prefix(keyword))?;
            let name: String = rest.chars().take_while(|c| is_identifier_char(*c)).collect();
            (name.len() > 1).then_some(name)
        })
        .collect()
}

/// Functions whose signatures differ between `old` and `new`, or that `new`
/// no longer defines. New functions aren't changes anyone has to react to.
pub fn changed_signatures(old: &str, new: &str) -> Vec<SignatureChange> {
    let (before, after) = (signatures(old), signatures(new));
    before
        .into_iter()
        .filter_map(|(name, old_signatures)| match after.get(&name) {
            Some(new_signatures) if *new_signatures == old_signatures => None,
            Some(new_signatures) => Some(SignatureChange {
                name,
                old: old_signatures.into_iter().collect::<Vec<_>>().join(" / "),
                new: Some(new_signatures.iter().cloned().collect::<Vec<_>>().join(" / ")),
            }),
            None => Some(SignatureChange { name, old: old_signatures.into_iter().collect::<Vec<_>>().join(" / "), new: None }),
        })
        .collect()
}

/// The name code elsewhere uses to refer to a file: its stem, or its folder
/// for `__init__.py`, `mod.rs`, `index.ts` and the like.
pub fn module_name(path: &str) -> Option<String> {
    let mut parts = path.rsplit('/');
    let file = parts.next()?;
    let stem = file.split('.').next()?;
    let name = if ["__init__", "mod", "index", "lib", "main"].contains(&stem) { parts.next()? } else { stem };
    (!name.is_empty()).then(|| name.to_string())
}

fn contains_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        let before_ok = text[..at].chars().next_back().is_none_or(|c| !is_identifier_char(c));
        let after_ok = text[at + word.len()..].chars().next().is_none_or(|c| !is_identifier_char(c));
        before_ok && after_ok
    })
}

/// Whether `content` refers to the changed file at all: names its module or
/// one of the types it defines.
pub fn refers_to(content: &str, module: Option<&str>, types: &BTreeSet<String>) -> bool {
    module.is_some_and(|module| contains_word(content, module)) || types.iter().any(|name| contains_word(content, name))
}

/// The lines in `content` that call any of `names`, skipping definitions and
/// comment lines.
pub fn find_calls(path: &str, content: &str, names: &[String]) -> Vec<CallSite> {
    let mut calls = Vec::new();
    for (index, line) in content.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') || trimmed.starts_with("//") || trimmed.starts_with('*') {
            continue;
        }
        if FUNCTION_KEYWORDS.iter().any(|keyword| trimmed.starts_with(keyword)) {
            continue;
        }
        let calls_one = names.iter().any(|name| {
            line.match_indices(name.as_str()).any(|(at, _)| {
                let before_ok = line[..at].chars().next_back().is_none_or(|c| !is_identifier_char(c));
                let after = line[at + name.len()..].trim_start();
                before_ok && after.starts_with('(')
            })
        });
        if calls_one {
            calls.push(CallSite { path: path.to_string(), line: index + 1, text: trimmed.chars().take(160).collect() });
        }
    }
    calls
}

/// Call sites grouped by file, at most `files` files: "a.py:7, 12; b.py:3".
pub fn describe_calls(calls: &[CallSite], files: usize) -> String {
    let mut grouped: Vec<(&str, Vec<usize>)> = Vec::new();
    for call in calls {
        match grouped.iter_mut().find(|(path, _)| *path == call.path) {
            Some((_, lines)) => lines.push(call.line),
            None => grouped.push((&call.path, vec![call.line])),
        }
    }
    let more = grouped.len().saturating_sub(files);
    let mut text = grouped
        .into_iter()
        .take(files)
        .map(|(path, lines)| {
            format!("{path}:{}", lines.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "))
        })
        .collect::<Vec<_>>()
        .join("; ");
    if more > 0 {
        text.push_str(&format!(" and {more} more file{}", if more == 1 { "" } else { "s" }));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const CART_BEFORE: &str = "class Cart:\n    def __init__(self):\n        self.items = {}\n\n    def add(self, item, price):\n        self.items[item] = price\n\n    def total(self) -> int:\n        return sum(self.items.values())\n\n    def clear(self):\n        self.items = {}\n";

    #[test]
    fn finds_changed_and_removed_functions_only() {
        let after = CART_BEFORE
            .replace("def total(self) -> int:", "def total(self, currency: str) -> int:")
            .replace("    def clear(self):\n        self.items = {}\n", "")
            + "\n    def count(self):\n        return len(self.items)\n";
        let changes = changed_signatures(CART_BEFORE, &after);
        assert_eq!(
            changes,
            vec![
                SignatureChange { name: "clear".into(), old: "clear(self)".into(), new: None },
                SignatureChange {
                    name: "total".into(),
                    old: "total(self) -> int".into(),
                    new: Some("total(self, currency: str) -> int".into()),
                },
            ]
        );
    }

    #[test]
    fn body_changes_and_reformatting_are_not_breaking() {
        let after = CART_BEFORE.replace("return sum(self.items.values())", "return 0").replace(
            "def add(self, item, price):",
            "def add(\n        self,\n        item,\n        price,\n    ):",
        );
        assert_eq!(changed_signatures(CART_BEFORE, &after), vec![]);
    }

    #[test]
    fn reads_signatures_in_several_languages() {
        let rust = "pub fn total(&self) -> u64 {\n    0\n}\nfn helper(a: i32,\n          b: i32) -> i32 { a + b }\n";
        let sigs = signatures(rust);
        assert!(sigs["total"].contains("total(&self) -> u64"), "{sigs:?}");
        assert!(sigs["helper"].contains("helper(a: i32, b: i32) -> i32"), "{sigs:?}");
        let ts = "export function total(items: Item[]): number {\n  return 0;\n}\n";
        assert!(signatures(ts)["total"].contains("total(items: Item[]): number"), "{:?}", signatures(ts));
        let go = "func (c *Cart) Total(currency string) int {\n\treturn 0\n}\n";
        assert!(signatures(go)["Total"].contains("Total(currency string) int"), "{:?}", signatures(go));
    }

    #[test]
    fn finds_calls_but_not_definitions_or_comments() {
        let orders = "from shoplite.cart import Cart\n\n# total() is cents\ndef checkout(cart):\n    due = cart.total()\n    subtotal = total_of(cart)\n    return due\n\ndef total(x):\n    pass\n";
        let calls = find_calls("shoplite/orders.py", orders, &["total".to_string()]);
        assert_eq!(calls, vec![CallSite { path: "shoplite/orders.py".into(), line: 5, text: "due = cart.total()".into() }]);
    }

    #[test]
    fn call_sites_are_grouped_by_file() {
        let call = |path: &str, line| CallSite { path: path.into(), line, text: String::new() };
        let calls = vec![call("a.py", 7), call("a.py", 12), call("b.py", 3), call("c.py", 1)];
        assert_eq!(describe_calls(&calls, 3), "a.py:7, 12; b.py:3; c.py:1");
        assert_eq!(describe_calls(&calls, 1), "a.py:7, 12 and 2 more files");
    }

    #[test]
    fn only_files_that_refer_to_the_changed_file_count() {
        let types = type_names(CART_BEFORE);
        assert!(types.contains("Cart"));
        let module = module_name("shoplite/cart.py");
        assert_eq!(module.as_deref(), Some("cart"));
        assert!(refers_to("from shoplite.cart import Cart", module.as_deref(), &types));
        assert!(refers_to("c = Cart()", None, &types));
        assert!(!refers_to("def add(a, b): return a + b  # cartridge", module.as_deref(), &types));
        assert_eq!(module_name("shoplite/__init__.py").as_deref(), Some("shoplite"));
        assert_eq!(module_name("src/cart/mod.rs").as_deref(), Some("cart"));
    }
}
