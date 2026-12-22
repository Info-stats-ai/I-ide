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

/// Markers of a Python block whose body is expected to raise: a call inside it
/// that fails is the point of the test, not a break.
const PY_RAISES_BLOCKS: &[&str] = &["assertRaises(", "assertRaisesRegex(", "pytest.raises("];
/// Markers of a one-line JS/TS check that the code on that line throws.
const JS_THROWS_LINES: &[&str] = &[".toThrow(", ".toThrowError(", ".rejects.", "assert.throws(", "assert.rejects("];

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// How a method is called on the caller's own object.
const OWN_RECEIVERS: &[&str] = &["self.", "cls."];

/// Whether `content` defines a method called `name`: a function whose first
/// parameter is the object itself (`def name(self`, `fn name(&mut self`).
fn defines_own_method(content: &str, name: &str) -> bool {
    content.lines().any(|line| {
        ["def ", "fn "].iter().any(|keyword| {
            let Some(at) = line.find(&format!("{keyword}{name}(")) else {
                return false;
            };
            let first = line[at + keyword.len() + name.len() + 1..].trim_start().trim_start_matches('&').trim_start();
            let first = first.strip_prefix("mut ").unwrap_or(first);
            ["self", "cls"].iter().any(|receiver| {
                first.strip_prefix(receiver).is_some_and(|rest| rest.chars().next().is_none_or(|c| !is_identifier_char(c)))
            })
        })
    })
}

/// The lines in `content` that call any of `names`, skipping definitions,
/// comment lines, and calls a test expects to fail (inside
/// `with self.assertRaises(...)` / `with pytest.raises(...)`, or on a line
/// checked with `toThrow` / `assert.throws`).
pub fn find_calls(path: &str, content: &str, names: &[String]) -> Vec<CallSite> {
    let mut calls = Vec::new();
    // Names this file also gives to a method of its own (`def quote(self, ...)`
    // in a test class, beside the module's `quote()`): `self.quote()` there
    // calls that method, not the changed function.
    let own_methods: Vec<&String> = names.iter().filter(|name| defines_own_method(content, name)).collect();
    // Indentation of the `with ...raises(...)` line we are inside, if any.
    let mut expects_error_at: Option<usize> = None;
    for (index, line) in content.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(indent) = expects_error_at {
            if indent_of(line) > indent {
                continue;
            }
            expects_error_at = None;
        }
        if trimmed.starts_with("with ") && PY_RAISES_BLOCKS.iter().any(|marker| trimmed.contains(marker)) {
            // `with pytest.raises(E): call()` on one line expects that call to fail too.
            if !trimmed.trim_end().ends_with(':') {
                continue;
            }
            expects_error_at = Some(indent_of(line));
            continue;
        }
        if JS_THROWS_LINES.iter().any(|marker| trimmed.contains(marker)) {
            continue;
        }
        if trimmed.starts_with('#') || trimmed.starts_with("//") || trimmed.starts_with('*') {
            continue;
        }
        if FUNCTION_KEYWORDS.iter().any(|keyword| trimmed.starts_with(keyword)) {
            continue;
        }
        let calls_one = names.iter().any(|name| {
            line.match_indices(name.as_str()).any(|(at, _)| {
                let before = &line[..at];
                let before_ok = before.chars().next_back().is_none_or(|c| !is_identifier_char(c));
                let after = line[at + name.len()..].trim_start();
                let own_method = own_methods.contains(&name) && OWN_RECEIVERS.iter().any(|receiver| before.ends_with(receiver));
                before_ok && after.starts_with('(') && !own_method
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

/// One parameter of a signature, as far as a call to it is concerned.
#[derive(Debug, Clone, PartialEq)]
struct Param {
    name: String,
    optional: bool,
    // `*args` / `...rest`: takes any number of extra positional arguments.
    variadic: bool,
    // `**kwargs`: takes any keyword.
    keywords: bool,
    // After a bare `*` or `*args`: can only be passed by keyword.
    keyword_only: bool,
}

/// Splits `text` at commas outside brackets and quotes.
fn split_top_level(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut current = String::new();
    for character in text.chars() {
        match quote {
            Some(q) if character == q => quote = None,
            Some(_) => {}
            None => match character {
                '"' | '\'' | '`' => quote = Some(character),
                '(' | '[' | '{' | '<' => depth += 1,
                ')' | ']' | '}' | '>' => depth -= 1,
                ',' if depth == 0 => {
                    parts.push(std::mem::take(&mut current));
                    continue;
                }
                _ => {}
            },
        }
        current.push(character);
    }
    parts.push(current);
    parts.into_iter().map(|part| part.trim().to_string()).filter(|part| !part.is_empty()).collect()
}

/// What's between a signature's first parentheses.
fn inside_parentheses(text: &str) -> Option<&str> {
    let open = text.find('(')?;
    let mut depth = 0i32;
    for (offset, character) in text[open..].char_indices() {
        match character {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[open + 1..open + offset]);
                }
            }
            _ => {}
        }
    }
    None
}

/// The parameters of a signature like `total(self, rate_bp: int, discount_bp: int = 0)`,
/// without a method's receiver (`self`, `cls`, `&self`, `this`).
fn parameters(signature: &str) -> Option<Vec<Param>> {
    let mut params = Vec::new();
    let mut keyword_only = false;
    for raw in split_top_level(inside_parentheses(signature)?) {
        let mut text = raw.as_str();
        if text == "/" {
            continue;
        }
        if text == "*" {
            keyword_only = true;
            continue;
        }
        let keywords = text.starts_with("**");
        let variadic = !keywords && (text.starts_with('*') || text.starts_with("..."));
        text = text.trim_start_matches('*').trim_start_matches("...").trim_start_matches('&');
        text = text.strip_prefix("mut ").unwrap_or(text).trim_start_matches('&');
        let name: String = text.chars().take_while(|c| is_identifier_char(*c)).collect();
        if name.is_empty() {
            continue;
        }
        let rest = &text[name.len()..];
        let optional = rest.trim_start().starts_with('?') || rest.contains('=');
        params.push(Param { name, optional, variadic, keywords, keyword_only: keyword_only && !variadic && !keywords });
        if variadic {
            keyword_only = true;
        }
    }
    if params.first().is_some_and(|first| matches!(first.name.as_str(), "self" | "cls" | "this")) {
        params.remove(0);
    }
    Some(params)
}

/// The arguments a call to `name` on `line` passes: how many by position,
/// which by keyword, and whether any are spread (`*xs`, `**kw`, `...xs`).
/// `None` if the call doesn't close on this line.
fn call_arguments(line: &str, name: &str) -> Option<(usize, Vec<String>, bool)> {
    let at = line.match_indices(name).find_map(|(at, _)| {
        let before_ok = line[..at].chars().next_back().is_none_or(|c| !is_identifier_char(c));
        let after = &line[at + name.len()..];
        (before_ok && after.trim_start().starts_with('(')).then_some(at + name.len())
    })?;
    let arguments = inside_parentheses(&line[at..])?;
    let mut positional = 0;
    let mut keywords = Vec::new();
    let mut spread = false;
    for argument in split_top_level(arguments) {
        if argument.starts_with('*') || argument.starts_with("...") {
            spread = true;
            continue;
        }
        let key: String = argument.chars().take_while(|c| is_identifier_char(*c)).collect();
        let after_key = argument[key.len()..].trim_start();
        if !key.is_empty() && after_key.starts_with('=') && !after_key.starts_with("==") {
            keywords.push(key);
        } else {
            positional += 1;
        }
    }
    Some((positional, keywords, spread))
}

/// Whether a call passing these arguments works with `signature`.
fn accepts(signature: &str, positional: usize, keywords: &[String]) -> bool {
    let Some(params) = parameters(signature) else {
        return false;
    };
    let slots: Vec<&Param> = params.iter().filter(|p| !p.keyword_only && !p.variadic && !p.keywords).collect();
    let takes_extra = params.iter().any(|p| p.variadic);
    let takes_any_keyword = params.iter().any(|p| p.keywords);
    if positional > slots.len() && !takes_extra {
        return false;
    }
    let filled: Vec<&str> = slots.iter().take(positional).map(|p| p.name.as_str()).collect();
    for keyword in keywords {
        let known = params.iter().any(|p| p.name == *keyword && !p.variadic && !p.keywords);
        if (!known && !takes_any_keyword) || filled.contains(&keyword.as_str()) {
            return false;
        }
    }
    params
        .iter()
        .filter(|p| !p.optional && !p.variadic && !p.keywords && !filled.contains(&p.name.as_str()))
        .all(|p| keywords.contains(&p.name))
}

/// Whether the call on `line` breaks with `change`: always for a removed
/// function; for a changed one, only if no new signature accepts the
/// arguments it passes. Renaming a parameter doesn't break a call that passes
/// it by position, and a new parameter with a default doesn't break any.
/// A call that can't be read (it runs over several lines, or spreads its
/// arguments) counts as breaking: better a warning too many than one missed.
pub fn call_breaks(change: &SignatureChange, line: &str) -> bool {
    let Some(new) = &change.new else {
        return true;
    };
    let Some((positional, keywords, spread)) = call_arguments(line, &change.name) else {
        return true;
    };
    if spread {
        return true;
    }
    !new.split(" / ").any(|signature| accepts(signature, positional, &keywords))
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
    fn calls_a_test_expects_to_fail_are_not_breaks() {
        // The real test file Bob's AI wrote in the Ledger demo.
        let test = "class T(unittest.TestCase):\n    def test_paid(self):\n        self.account.pay(Money(1), \"cash\")\n\n    def test_pay_requires_method(self):\n        with self.assertRaises(TypeError):\n            self.account.pay(Money(100))\n\n        self.account.pay(Money(5))\n\ndef test_raises():\n    with pytest.raises(TypeError): account.pay(Money(1))\n    with pytest.raises(\n        TypeError,\n    ):\n        account.pay(Money(2))\n    account.pay(Money(3))\n";
        let lines: Vec<usize> = find_calls("tests/test_payments.py", test, &["pay".to_string()]).iter().map(|call| call.line).collect();
        // Line 9 is after the block ends, so it still counts; so does line 17.
        // Line 13's `with pytest.raises(` spans lines; its body (line 16) is
        // not skipped because the opening line doesn't end in ':': it still
        // counts, which errs on the side of warning.
        assert_eq!(lines, vec![3, 9, 16, 17]);

        let js = "it('throws', () => {\n  expect(() => pay(1)).toThrow(TypeError);\n  assert.throws(() => pay(2));\n  pay(3, 'cash');\n});\n";
        let lines: Vec<usize> = find_calls("pay.test.ts", js, &["pay".to_string()]).iter().map(|call| call.line).collect();
        assert_eq!(lines, vec![4]);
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


    fn change(old: &str, new: &str) -> SignatureChange {
        SignatureChange { name: old.split('(').next().unwrap().to_string(), old: old.into(), new: Some(new.into()) }
    }

    /// Found in the demo on 2026-12-22: a test class had its own helper
    /// `quote(self)`, and every `self.quote()` was listed as a call to the
    /// module's `quote()` after its signature changed.
    #[test]
    fn a_files_own_method_of_the_same_name_is_not_a_call() {
        let test = "from shop.pricing import quote\n\nclass QuoteTest(unittest.TestCase):\n    def quote(self, express=False):\n        return quote(self.cart, self.ada, TODAY)\n\n    def test_plain(self):\n        q = self.quote()\n        self.assertEqual(quote(cart, self.ada, TODAY).discount, ZERO)\n";
        let lines: Vec<usize> = find_calls("tests/test_pricing.py", test, &["quote".to_string()]).iter().map(|call| call.line).collect();
        assert_eq!(lines, vec![5, 9], "the two real calls, not `self.quote()` on line 8");
        // Without a method of its own by that name, `self.quote()` may be an
        // imported function kept on the object: it still counts.
        let other = "class T:\n    def test_plain(self):\n        q = self.quote()\n";
        assert_eq!(find_calls("tests/test_other.py", other, &["quote".to_string()]).len(), 1);
        // A method on another object is still a call to it.
        let orders = "class Orders:\n    def total(self):\n        return 0\n\n    def report(self, cart):\n        return cart.total() + self.total()\n";
        assert_eq!(find_calls("shop/orders.py", orders, &["total".to_string()]).len(), 1);
    }

    #[test]
    fn a_renamed_parameter_only_breaks_calls_that_name_it() {
        let renamed = change("times(self, quantity: int) -> Money", "times(self, count: int) -> Money");
        assert!(!call_breaks(&renamed, "total = total + unit_price.times(quantity)"));
        assert!(call_breaks(&renamed, "price.times(quantity=3)"));
        assert!(!call_breaks(&renamed, "price.times(count=3)"));
    }

    #[test]
    fn new_parameters_break_only_without_a_default() {
        let required = change("total(self, rate_bp: int) -> Money", "total(self, rate_bp: int, discount_bp: int) -> Money");
        assert!(call_breaks(&required, "return self.invoice.total(self.rate_bp) - paid"));
        assert!(!call_breaks(&required, "return self.invoice.total(self.rate_bp, 0) - paid"));
        assert!(!call_breaks(&required, "invoice.total(825, discount_bp=0)"));
        let defaulted = change("total(self, rate_bp: int) -> Money", "total(self, rate_bp: int, discount_bp: int = 0) -> Money");
        assert!(!call_breaks(&defaulted, "invoice.total(825)"));
    }

    #[test]
    fn removed_parameters_and_functions_break() {
        let fewer = change("pay(self, amount: Money, note: str)", "pay(self, amount: Money)");
        assert!(call_breaks(&fewer, "account.pay(Money(5), \"cash\")"));
        assert!(!call_breaks(&fewer, "account.pay(Money(5))"));
        let removed = SignatureChange { name: "clear".into(), old: "clear(self)".into(), new: None };
        assert!(call_breaks(&removed, "cart.clear()"));
    }

    #[test]
    fn calls_that_cant_be_read_count_as_breaking() {
        let required = change("total(self, rate_bp: int)", "total(self, rate_bp: int, discount_bp: int)");
        assert!(call_breaks(&required, "invoice.total("), "runs over several lines");
        assert!(call_breaks(&required, "invoice.total(*rates)"), "spread arguments");
    }

    #[test]
    fn other_languages_and_variadics() {
        let ts = change("format(amount: number)", "format(amount: number, currency?: string)");
        assert!(!call_breaks(&ts, "const label = format(total);"));
        let rust = change("fn total(&self) -> u64", "fn total(&self, rate: u32) -> u64");
        assert!(call_breaks(&SignatureChange { name: "total".into(), ..rust.clone() }, "let t = cart.total();"));
        let variadic = change("log(message)", "log(message, *details)");
        assert!(!call_breaks(&variadic, "log(\"saved\", path, size)"));
        let keyword_only = change("send(to)", "send(to, *, retries)");
        assert!(call_breaks(&keyword_only, "send(\"bob\")"));
        assert!(!call_breaks(&keyword_only, "send(\"bob\", retries=3)"));
    }
}
