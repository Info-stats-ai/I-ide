//! Team code memory and live affected tests.
//!
//! Code memory: an index of the functions and types defined across the
//! project (the team's synced code and this person's own), kept current as
//! files are saved and arrive, so an AI can find what already exists before
//! writing a second copy of it. Local, line-based and free: no model calls,
//! no embeddings, a search takes microseconds.
//!
//! Affected tests: when a teammate's change lands, which test files exercise
//! the functions it touched, and the command that runs just those.

use std::collections::{HashMap, HashSet};

use crate::breaking_changes::{self, Definition};

/// A function or type somewhere in the project.
#[derive(Debug, Clone, PartialEq)]
pub struct Symbol {
    pub name: String,
    pub signature: String,
    pub line: usize,
}

/// One search result.
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    pub path: String,
    pub symbol: Symbol,
    pub score: u32,
}

/// Every source file's definitions, by path.
#[derive(Default)]
pub struct CodeIndex {
    files: HashMap<String, Vec<Symbol>>,
}

pub fn is_source_path(path: &str) -> bool {
    !path.starts_with(".i-ide/")
        && path
            .rsplit('.')
            .next()
            .is_some_and(|extension| breaking_changes::SOURCE_EXTENSIONS.contains(&extension))
}

/// The functions and types `content` defines, in file order.
pub fn outline(content: &str) -> Vec<Symbol> {
    let mut symbols: Vec<Symbol> = breaking_changes::definitions(content)
        .into_iter()
        .chain(breaking_changes::type_definitions(content))
        .map(|Definition { name, signature, line }| Symbol { name, signature, line })
        .collect();
    symbols.sort_by_key(|symbol| symbol.line);
    symbols
}

impl CodeIndex {
    pub fn update(&mut self, path: &str, content: &str) {
        if !is_source_path(path) {
            return;
        }
        let symbols = outline(content);
        if symbols.is_empty() {
            self.files.remove(path);
        } else {
            self.files.insert(path.to_string(), symbols);
        }
    }

    /// Replaces the whole index, after a fresh read of the project.
    pub fn replace(&mut self, files: impl IntoIterator<Item = (String, String)>) {
        self.files.clear();
        for (path, content) in files {
            self.update(&path, &content);
        }
    }

    pub fn len(&self) -> usize {
        self.files.values().map(Vec::len).sum()
    }

    /// The best `limit` matches for `query`, best first.
    pub fn search(&self, query: &str, limit: usize) -> Vec<Match> {
        let wanted = query_words(query);
        if wanted.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<Match> = self
            .files
            .iter()
            .flat_map(|(path, symbols)| {
                symbols.iter().filter_map(|symbol| {
                    let score = score(&wanted, &symbol.name, &symbol.signature, path);
                    (score > 0).then(|| Match { path: path.clone(), symbol: symbol.clone(), score })
                })
            })
            .collect();
        found.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then(a.path.len().cmp(&b.path.len()))
                .then(a.path.cmp(&b.path))
                .then(a.symbol.line.cmp(&b.symbol.line))
        });
        found.truncate(limit);
        found
    }
}

const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "into", "add", "make", "use", "using", "new", "get", "set",
    "should", "can", "please", "code", "function", "functions", "file", "files", "write", "create", "implement",
    "self", "str", "int", "none", "true", "false", "return", "returns", "let", "mut", "pub", "def", "fn",
];

/// Splits `snake_case`, `camelCase` and prose into lowercase word stems.
pub fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    for piece in text.split(|c: char| !c.is_alphanumeric()) {
        let mut current = String::new();
        let mut previous_lower = false;
        for character in piece.chars() {
            if character.is_uppercase() && previous_lower && !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            previous_lower = character.is_lowercase() || character.is_ascii_digit();
            current.extend(character.to_lowercase());
        }
        if !current.is_empty() {
            words.push(current);
        }
    }
    words.into_iter().filter(|word| word.len() >= 3).map(|word| stem(&word)).collect()
}

fn stem(word: &str) -> String {
    for suffix in ["ing", "ies", "es", "ed", "s"] {
        if let Some(root) = word.strip_suffix(suffix)
            && root.len() >= 3
        {
            return if suffix == "ies" { format!("{root}y") } else { root.to_string() };
        }
    }
    word.to_string()
}

pub fn query_words(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    words(query)
        .into_iter()
        .filter(|word| !STOP_WORDS.contains(&word.as_str()))
        .filter(|word| seen.insert(word.clone()))
        .take(24)
        .collect()
}

/// How well a definition matches the query words: its name counts most,
/// then its parameters, then the file it's in. Zero when only the path
/// matches, so a file name alone doesn't flood the results.
pub fn score(wanted: &[String], name: &str, signature: &str, path: &str) -> u32 {
    let name_words = words(name);
    let signature_words = words(signature);
    let path_words = words(path);
    let mut score = 0;
    let mut matched_symbol = false;
    for word in wanted {
        if name_words.iter().any(|candidate| candidate == word) {
            score += 4;
            matched_symbol = true;
        } else if name_words
            .iter()
            .any(|candidate| candidate.len() >= 4 && word.len() >= 4 && (candidate.starts_with(word.as_str()) || word.starts_with(candidate.as_str())))
        {
            score += 2;
            matched_symbol = true;
        } else if signature_words.iter().any(|candidate| candidate == word) {
            score += 1;
            matched_symbol = true;
        } else if path_words.iter().any(|candidate| candidate == word) {
            score += 1;
        }
    }
    if matched_symbol { score } else { 0 }
}

/// Whether `path` holds tests, by the usual naming conventions.
pub fn is_test_path(path: &str) -> bool {
    let file = path.rsplit('/').next().unwrap_or(path);
    let in_tests_folder = path.split('/').any(|part| part == "tests" || part == "test" || part == "__tests__");
    let source = is_source_path(path);
    source
        && (file.starts_with("test_")
            || file.contains("_test.")
            || file.contains(".test.")
            || file.contains(".spec.")
            || (in_tests_folder && file.ends_with(".py") && file != "__init__.py" && file != "conftest.py")
            || (in_tests_folder && file.ends_with(".rs")))
}

/// Whether a test command ended without running any test: the files it was
/// given hold helpers, not tests. That isn't a failure, whatever the exit code.
pub fn ran_no_tests(output: &str) -> bool {
    let lowered = output.to_lowercase();
    // Python's unittest, then pytest, then Jest and Vitest.
    lowered.contains("no tests ran")
        || lowered.lines().any(|line| line.trim() == "ran 0 tests in 0.000s" || line.trim().starts_with("ran 0 tests in "))
        || lowered.contains("collected 0 items")
        || lowered.contains("no tests found")
        || lowered.contains("no test files found")
}

/// The packages a failed test run was missing, when that is the whole of why
/// it failed: test files that could not even start because something they
/// import isn't installed on this computer (a heavy project's torch, say).
/// That says nothing about the change that set the run off. Empty when a
/// test really failed, when something else went wrong too, or when what is
/// missing is a module of the project itself (`is_project_module`): then the
/// change may well have broken it.
pub fn only_missing_packages(output: &str, is_project_module: impl Fn(&str) -> bool) -> Vec<String> {
    let mut missing: Vec<String> = Vec::new();
    let (mut errors, mut could_not_start) = (0usize, 0usize);
    for line in output.lines() {
        let line = line.trim();
        // A test that ran and failed (unittest, then pytest, then both of
        // their last lines).
        if line.starts_with("FAIL:")
            || (line.starts_with("FAILED ") && !line.starts_with("FAILED ("))
            || (line.starts_with("FAILED (") && line.contains("failures="))
            || (line.contains(" failed") && (line.contains(" passed") || line.contains(" in ")))
        {
            return Vec::new();
        }
        if line.starts_with("ERROR:") {
            errors += 1;
        }
        if line.starts_with("ImportError: Failed to import test module") {
            could_not_start += 1;
        }
        let named = line
            .strip_prefix("ModuleNotFoundError: No module named ")
            .or_else(|| line.strip_prefix("E   ModuleNotFoundError: No module named "));
        if let Some(named) = named {
            // 'torch.nn'. Did you mean ...  ->  torch
            let name: String = named.trim_start_matches(['\'', '"']).chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            if name.is_empty() || is_project_module(&name) {
                return Vec::new();
            }
            if !missing.contains(&name) {
                missing.push(name);
            }
        }
    }
    // unittest names each test file that could not start as an error: any
    // error beyond those is something else.
    if errors > could_not_start {
        return Vec::new();
    }
    missing.sort();
    missing
}

/// Functions whose signature or body differ between `old` and `new`, or that
/// `new` removed: what a test might now see behave differently.
pub fn changed_functions(old: &str, new: &str) -> Vec<String> {
    let blocks = |content: &str| -> HashMap<String, Vec<String>> {
        let lines: Vec<&str> = content.lines().collect();
        let definitions = breaking_changes::definitions(content);
        let mut blocks: HashMap<String, Vec<String>> = HashMap::new();
        for (index, definition) in definitions.iter().enumerate() {
            let start = definition.line - 1;
            let end = definitions.get(index + 1).map_or(lines.len(), |next| next.line - 1);
            let body: String = lines[start..end.max(start)].iter().map(|line| line.trim_end()).collect::<Vec<_>>().join("\n");
            blocks.entry(definition.name.clone()).or_default().push(body.trim_end().to_string());
        }
        blocks
    };
    let (before, after) = (blocks(old), blocks(new));
    let mut changed: Vec<String> = before
        .iter()
        .filter(|(name, body)| after.get(*name) != Some(*body))
        .map(|(name, _)| name.clone())
        .chain(after.keys().filter(|name| !before.contains_key(*name)).cloned())
        .collect();
    changed.sort();
    changed.dedup();
    changed
}

/// The test files among `tests` that mention one of `names` or the changed
/// file's module: the ones worth running after the change.
pub fn affected_tests(tests: &[(String, String)], names: &[String], module: Option<&str>) -> Vec<String> {
    tests
        .iter()
        .filter(|(_, content)| {
            names.iter().any(|name| breaking_changes::contains_word_in(content, name))
                || module.is_some_and(|module| breaking_changes::contains_word_in(content, module))
        })
        .map(|(path, _)| path.clone())
        .collect()
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The command that runs just `tests`, from the project root, or `None` for
/// a language whose tests are too slow to run on every change (Rust compiles
/// first) or with no runner set up. `has_file` says whether a file exists at
/// the project root.
pub fn test_command(tests: &[String], has_file: impl Fn(&str) -> bool, package_json: Option<&str>) -> Option<String> {
    let of = |extensions: &[&str]| -> Vec<&String> {
        tests
            .iter()
            .filter(|path| path.rsplit('.').next().is_some_and(|extension| extensions.contains(&extension)))
            .collect()
    };
    let python = of(&["py"]);
    if !python.is_empty() {
        let interpreter = if has_file(".venv/bin/python") {
            ".venv/bin/python"
        } else if has_file("venv/bin/python") {
            "venv/bin/python"
        } else {
            "python3"
        };
        let files = python.iter().map(|path| shell_quote(path)).collect::<Vec<_>>().join(" ");
        return Some(format!(
            "if {interpreter} -c 'import pytest' 2>/dev/null; then {interpreter} -m pytest -q -x -p no:cacheprovider {files}; \
             else {interpreter} -m unittest {files}; fi"
        ));
    }
    let go = of(&["go"]);
    if !go.is_empty() {
        let mut packages: Vec<String> = go
            .iter()
            .map(|path| match path.rsplit_once('/') {
                Some((folder, _)) => format!("./{folder}/"),
                None => "./".to_string(),
            })
            .collect();
        packages.sort();
        packages.dedup();
        return Some(format!("go test {}", packages.iter().map(|package| shell_quote(package)).collect::<Vec<_>>().join(" ")));
    }
    let script = of(&["ts", "tsx", "js", "jsx", "mjs", "cjs"]);
    if !script.is_empty() {
        let package_json = package_json?;
        let files = script.iter().map(|path| shell_quote(path)).collect::<Vec<_>>().join(" ");
        if package_json.contains("\"vitest\"") {
            return Some(format!("npx --no-install vitest run {files}"));
        }
        if package_json.contains("\"jest\"") {
            return Some(format!("npx --no-install jest {files}"));
        }
    }
    None
}

/// The lines of a failed test run worth showing: assertion and error lines
/// first, then the tail.
pub fn failure_excerpt(output: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = output.lines().map(str::trim_end).filter(|line| !line.trim().is_empty()).collect();
    let key: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| {
            let lowered = line.to_lowercase();
            ["error", "fail", "assert", "expected", "panic", "traceback", "exception"]
                .iter()
                .any(|needle| lowered.contains(needle))
        })
        .collect();
    let chosen: Vec<&str> = if key.is_empty() {
        lines.iter().rev().take(max_lines).rev().copied().collect()
    } else {
        key.into_iter().take(max_lines).collect()
    };
    chosen.into_iter().map(|line| line.chars().take(200).collect::<String>()).collect::<Vec<_>>().join("\n")
}

/// A failing test named in a test run's output, and where to open it.
#[derive(Debug, Clone, PartialEq)]
pub struct TestFailure {
    pub name: String,
    /// As the output gives it: project-relative, or absolute from a traceback.
    pub file: Option<String>,
    /// 1-based, when the output says.
    pub line: Option<u32>,
}

/// The failing tests in unittest or pytest output, at most `max`.
pub fn test_failures(output: &str, max: usize) -> Vec<TestFailure> {
    let mut failures: Vec<TestFailure> = Vec::new();
    for raw in output.lines() {
        let line = raw.trim();
        // unittest: "FAIL: test_x (tests.test_pricing.QuoteTest.test_x)"
        if let Some(rest) = line.strip_prefix("FAIL: ").or_else(|| line.strip_prefix("ERROR: ")) {
            let (name, location) = match rest.split_once(" (") {
                Some((name, location)) => (name.trim(), location.trim_end_matches(')')),
                None => (rest.trim(), ""),
            };
            let module: Vec<&str> = location
                .split('.')
                .take_while(|part| part.chars().next().is_some_and(|c| c.is_lowercase()) && *part != name)
                .collect();
            let file = (!module.is_empty()).then(|| format!("{}.py", module.join("/")));
            if !failures.iter().any(|failure| failure.name == name) {
                failures.push(TestFailure { name: name.to_string(), file, line: None });
            }
            continue;
        }
        // pytest: "FAILED tests/test_x.py::TestC::test_y - AssertionError"
        // (not unittest's closing "FAILED (failures=3)").
        if let Some(rest) = line.strip_prefix("FAILED ")
            && rest.contains("::")
        {
            let id = rest.split(" - ").next().unwrap_or(rest).trim();
            let mut parts = id.split("::");
            let file = parts.next().map(str::to_string);
            let name = id.rsplit("::").next().unwrap_or(id).to_string();
            if !failures.iter().any(|failure| failure.name == name) {
                failures.push(TestFailure { name, file, line: None });
            }
            continue;
        }
        // A traceback frame inside a failing test gives its exact line:
        // File "/x/tests/test_pricing.py", line 42, in test_x
        if let Some(rest) = line.strip_prefix("File \"")
            && let Some((path, after)) = rest.split_once("\", line ")
        {
            let mut after = after.split(", in ");
            let number = after.next().and_then(|number| number.trim().parse::<u32>().ok());
            let function = after.next().map(str::trim);
            if let Some(failure) = failures.iter_mut().rev().find(|failure| Some(failure.name.as_str()) == function) {
                failure.file = Some(path.to_string());
                failure.line = number;
            }
        }
    }
    failures.truncate(max);
    failures
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failing_tests_are_found_with_where_to_open_them() {
        let unittest = "\
======================================================================
FAIL: test_coupon_comes_off_before_tax (tests.test_pricing.QuoteTest.test_coupon_comes_off_before_tax)
----------------------------------------------------------------------
Traceback (most recent call last):
  File \"/Users/me/shop/tests/test_pricing.py\", line 42, in test_coupon_comes_off_before_tax
    self.assertEqual(q.total, Money(7_521))
AssertionError: Money(cents=7469) != Money(cents=7521)
======================================================================
ERROR: test_refund (tests.test_store.StoreTest)
----------------------------------------------------------------------
Ran 50 tests in 0.007s

FAILED (failures=1, errors=1)
";
        assert_eq!(
            test_failures(unittest, 5),
            [
                TestFailure {
                    name: "test_coupon_comes_off_before_tax".into(),
                    file: Some("/Users/me/shop/tests/test_pricing.py".into()),
                    line: Some(42),
                },
                TestFailure { name: "test_refund".into(), file: Some("tests/test_store.py".into()), line: None },
            ]
        );
        let pytest = "FAILED tests/test_cart.py::CartTest::test_total - assert 3 == 4\nFAILED tests/test_money.py::test_round\n";
        let found = test_failures(pytest, 5);
        assert_eq!(found[0], TestFailure { name: "test_total".into(), file: Some("tests/test_cart.py".into()), line: None });
        assert_eq!(found[1].name, "test_round");
        assert_eq!(test_failures(pytest, 1).len(), 1);
    }

    const CART: &str = "class Cart:\n    def __init__(self):\n        self.items = {}\n\n    def add_item(self, item, price):\n        self.items[item] = price\n\n    def total(self) -> int:\n        return sum(self.items.values())\n";
    const MONEY: &str = "def format_price(cents: int) -> str:\n    return f\"${cents / 100:.2f}\"\n\ndef apply_discount(cents, percent):\n    return cents * (100 - percent) // 100\n";

    #[test]
    fn a_run_that_found_no_tests_is_not_a_failure() {
        // What `python3 -m unittest tests/helpers.py` really prints (exit 5).
        let unittest = "\n----------------------------------------------------------------------\nRan 0 tests in 0.000s\n\nNO TESTS RAN\n";
        assert!(ran_no_tests(unittest));
        assert!(ran_no_tests("collected 0 items\n\n===== no tests ran in 0.01s ====="));
        assert!(ran_no_tests("No tests found, exiting with code 1"));
        // Real results are left alone.
        assert!(!ran_no_tests("Ran 50 tests in 0.012s\n\nOK"));
        assert!(!ran_no_tests("Ran 3 tests in 0.004s\n\nFAILED (errors=1)"));
        assert!(!ran_no_tests("AttributeError: 'PaymentGateway' object has no attribute 'refund_split'"));
    }

    #[test]
    fn finds_existing_code_by_meaningful_words() {
        let mut index = CodeIndex::default();
        index.update("shoplite/cart.py", CART);
        index.update("shoplite/money.py", MONEY);
        index.update("README.md", "def not_code(): pass");
        assert_eq!(index.len(), 5);

        let found = index.search("Show the cart total as a formatted price", 3);
        assert_eq!(found[0].symbol.name, "format_price");
        assert!(found.iter().any(|hit| hit.symbol.name == "total"));

        let found = index.search("discounts", 5);
        assert_eq!(found[0].symbol.name, "apply_discount");
        assert_eq!(found[0].symbol.line, 4);

        // A file name alone isn't a match.
        assert!(index.search("money", 5).is_empty());
        assert!(index.search("the and for", 5).is_empty());
    }

    #[test]
    fn splits_names_into_words() {
        assert_eq!(words("addItem total_price HTTPServer"), vec!["add", "item", "total", "price", "httpserver"]);
        assert_eq!(stem("discounts"), "discount");
        assert_eq!(stem("categories"), "category");
    }

    #[test]
    fn body_changes_count_for_tests() {
        let changed = CART.replace("return sum(self.items.values())", "return sum(self.items.values()) * 2");
        assert_eq!(changed_functions(CART, &changed), vec!["total"]);
        let removed = CART.replace("    def total(self) -> int:\n        return sum(self.items.values())\n", "");
        assert_eq!(changed_functions(CART, &removed), vec!["total"]);
        assert!(changed_functions(CART, CART).is_empty());
    }

    #[test]
    fn picks_the_tests_that_touch_the_change() {
        assert!(is_test_path("tests/test_cart.py"));
        assert!(is_test_path("cart_test.go"));
        assert!(is_test_path("src/cart.test.ts"));
        assert!(!is_test_path("tests/__init__.py"));
        assert!(!is_test_path("shoplite/cart.py"));
        let tests = vec![
            ("tests/test_cart.py".to_string(), "from shoplite.cart import Cart\n".to_string()),
            ("tests/test_money.py".to_string(), "from shoplite.money import format_price\n".to_string()),
        ];
        assert_eq!(affected_tests(&tests, &["total".into()], Some("cart")), vec!["tests/test_cart.py"]);
        assert_eq!(affected_tests(&tests, &["format_price".into()], Some("money")), vec!["tests/test_money.py"]);
    }

    #[test]
    fn runs_only_the_affected_tests() {
        let none = |_: &str| false;
        let python = test_command(&["tests/test_cart.py".into()], none, None).unwrap();
        assert!(python.contains("python3 -m unittest 'tests/test_cart.py'"));
        assert!(python.contains("pytest -q -x"));
        let venv = test_command(&["tests/test_cart.py".into()], |path| path == ".venv/bin/python", None).unwrap();
        assert!(venv.starts_with("if .venv/bin/python"));
        assert_eq!(test_command(&["cart/cart_test.go".into()], none, None).unwrap(), "go test './cart/'");
        assert_eq!(
            test_command(&["src/a.test.ts".into()], none, Some("{\"devDependencies\": {\"vitest\": \"1\"}}")).unwrap(),
            "npx --no-install vitest run 'src/a.test.ts'"
        );
        assert_eq!(test_command(&["src/a.test.ts".into()], none, None), None);
        assert_eq!(test_command(&["tests/cart.rs".into()], none, None), None);
    }

    #[test]
    fn shows_the_lines_that_explain_a_failure() {
        let output = "....F\n======\nFAIL: test_total (tests.test_cart.CartTests)\nTraceback (most recent call last):\n  File x\nAssertionError: 3 != 6\n\nRan 5 tests\n";
        let excerpt = failure_excerpt(output, 4);
        assert!(excerpt.contains("FAIL: test_total"));
        assert!(excerpt.contains("AssertionError: 3 != 6"));
    }

    #[test]
    fn tests_that_could_not_start_for_a_missing_package_are_not_a_failure() {
        let no_torch = "......E\n======================================================================\n\
            ERROR: test_inference (unittest.loader._FailedTest.test_inference)\n\
            ----------------------------------------------------------------------\n\
            ImportError: Failed to import test module: test_inference\nTraceback (most recent call last):\n\
            \x20 File \"test/test_inference.py\", line 9, in <module>\n    import torch\n\
            ModuleNotFoundError: No module named 'torch'\n\n\nRan 7 tests in 0.000s\n\nFAILED (errors=1)\n";
        assert_eq!(only_missing_packages(no_torch, |_| false), vec!["torch".to_string()]);
        // The project's own module is missing: the change may have broken it.
        assert!(only_missing_packages(&no_torch.replace("'torch'", "'shop.giftwrap'"), |module| module == "shop").is_empty());
        // A test really failed as well: that is a failure.
        let and_a_failure = format!("FAIL: test_total (tests.test_cart.CartTests)\n{no_torch}").replace("FAILED (errors=1)", "FAILED (failures=1, errors=1)");
        assert!(only_missing_packages(&and_a_failure, |_| false).is_empty());
        // Another kind of error beside the missing package.
        let and_an_error = format!("ERROR: test_x (tests.test_cart.CartTests)\nTypeError: bad\n{no_torch}");
        assert!(only_missing_packages(&and_an_error, |_| false).is_empty());
        // pytest stopping at a file it could not collect.
        let pytest = "ERROR collecting test/test_inference.py\nE   ModuleNotFoundError: No module named 'torch.nn'\n\
            !!!!!!! Interrupted: 1 error during collection !!!!!!!\n1 error in 0.05s\n";
        assert_eq!(only_missing_packages(pytest, |_| false), vec!["torch".to_string()]);
        assert!(only_missing_packages("1 failed, 3 passed in 0.10s\n", |_| false).is_empty());
        assert!(only_missing_packages("Ran 3 tests in 0.001s\n\nOK\n", |_| false).is_empty());
    }
}
