//! A pull request from the git already on this computer. The files of one
//! AI run go to the project's remote as a branch of their own, and the
//! remote's "new pull request" page opens filled in. Nothing is checked
//! out, staged or committed in the person's copy, and nothing passes
//! through I's server: the push uses the person's own git sign-in.

use anyhow::{Context as _, Result, anyhow, bail};
use std::path::Path;
use std::process::{Command, Stdio};

/// What was sent: the branch on the remote, and the page to open a pull
/// request for it when the remote is a host this knows.
#[derive(Debug, PartialEq)]
pub struct Sent {
    pub branch: String,
    pub page: Option<String>,
}

fn git(root: &Path, index: Option<&Path>, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    // Never stops to ask for a password: a push that needs one fails with
    // git's own words instead of hanging.
    command.arg("-C").arg(root).args(args).stdin(Stdio::null()).env("GIT_TERMINAL_PROMPT", "0");
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let output = command.output().context("git isn't installed on this computer")?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        let reason = said.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("git refused");
        bail!("{}", reason.trim_start_matches("fatal: ").trim_start_matches("error: "));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// A branch name from what the run was about: "i/fix-the-cart-total-1a2b".
pub fn branch_name(title: &str, unique: &str) -> String {
    let mut slug = String::new();
    for character in title.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 40 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() { format!("i/changes-{unique}") } else { format!("i/{slug}-{unique}") }
}

/// The pull request's title and text, from what the AI said about its run:
/// its first line, and the rest with the files it changed.
pub fn title_and_body(said: &str, files: &[String]) -> (String, String) {
    let plain = |line: &str| line.trim().trim_start_matches(['#', '*', '-', '>', ' ']).replace(['`', '*'], "").trim().to_string();
    let first = said.lines().map(plain).find(|line| !line.is_empty());
    let title = match first {
        // Its first sentence, and no more than a title's length of it,
        // ending on a whole word.
        Some(line) => {
            let sentence = line.split_inclusive(". ").next().unwrap_or(&line).trim();
            let mut title = String::new();
            for word in sentence.split_whitespace() {
                if !title.is_empty() && title.chars().count() + 1 + word.chars().count() > 72 {
                    break;
                }
                if !title.is_empty() {
                    title.push(' ');
                }
                title.push_str(word);
            }
            title.chars().take(72).collect::<String>().trim_end_matches(['.', ':', ',']).to_string()
        }
        None => match files {
            [] => "Changes from I".to_string(),
            [only] => format!("Change {}", only.rsplit('/').next().unwrap_or(only)),
            [first, rest @ ..] => format!("Change {} and {} more", first.rsplit('/').next().unwrap_or(first), rest.len()),
        },
    };
    let mut body: String = said.trim().chars().take(1500).collect();
    if !body.is_empty() {
        body.push_str("\n\n");
    }
    body.push_str("Files:\n");
    for file in files.iter().take(30) {
        body.push_str(&format!("- {file}\n"));
    }
    (title, body)
}

/// What teammates said about the run in I, for the end of a pull request's
/// text: who accepted it, and who asked for changes, with their note.
/// `None` when nobody has said anything.
pub fn reviewed_words(accepted: &[String], asked: &[(String, Option<String>)]) -> Option<String> {
    if accepted.is_empty() && asked.is_empty() {
        return None;
    }
    let mut words = String::from("\nReviewed in I:\n");
    match accepted {
        [] => {}
        [only] => words.push_str(&format!("- Accepted by {only}\n")),
        [first @ .., last] => words.push_str(&format!("- Accepted by {} and {last}\n", first.join(", "))),
    }
    for (who, note) in asked {
        let note: String = note.as_deref().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ").chars().take(300).collect();
        if note.is_empty() {
            words.push_str(&format!("- {who} asked for changes\n"));
        } else {
            words.push_str(&format!("- {who} asked for changes: {note}\n"));
        }
    }
    Some(words)
}

fn encoded(text: &str, keep_slash: bool) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            b'/' if keep_slash => out.push('/'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The page where a pull request for `branch` is opened, for a remote on
/// GitHub, GitLab or Bitbucket (their own servers included). `None` for a
/// remote this can't read or a host it doesn't know.
pub fn new_request_page(remote: &str, branch: &str, title: &str, body: &str) -> Option<String> {
    let remote = remote.trim();
    let (host, path) = match remote.split_once("://") {
        Some((_, rest)) => {
            let rest = rest.rsplit_once('@').map_or(rest, |(_, rest)| rest);
            rest.split_once('/')?
        }
        // The short form: git@host:owner/name.git
        None => remote.split_once('@')?.1.split_once(':')?,
    };
    let host = host.split(':').next()?;
    let path = path.trim_matches('/').trim_end_matches(".git");
    if host.is_empty() || path.is_empty() || !path.contains('/') {
        return None;
    }
    let (branch, title, body) = (encoded(branch, true), encoded(title, false), encoded(body, false));
    if host.contains("github") {
        Some(format!("https://{host}/{path}/compare/{branch}?expand=1&title={title}&body={body}"))
    } else if host.contains("gitlab") {
        Some(format!(
            "https://{host}/{path}/-/merge_requests/new?merge_request%5Bsource_branch%5D={branch}&merge_request%5Btitle%5D={title}&merge_request%5Bdescription%5D={body}"
        ))
    } else if host.contains("bitbucket") {
        Some(format!("https://{host}/{path}/pull-requests/new?source={branch}&title={title}"))
    } else {
        None
    }
}

/// Sends `files` as they are now, on top of the last commit, to the remote
/// "origin" as `branch`. The person's branch, their staged changes and
/// their files are left exactly as they were: the commit is made beside
/// them and pushed, never checked out.
pub fn send_as_branch(root: &Path, files: &[String], branch: &str, title: &str, body: &str) -> Result<Sent> {
    if files.is_empty() {
        bail!("there are no files to send");
    }
    let head = git(root, None, &["rev-parse", "--verify", "HEAD"]).map_err(|_| anyhow!("this project has no commit yet to start a branch from"))?;
    let remote = git(root, None, &["remote", "get-url", "origin"]).map_err(|_| anyhow!("this project has no remote called origin to send a branch to"))?;
    let scratch = tempfile::tempdir()?;
    let index = scratch.path().join("index");
    git(root, Some(&index), &["read-tree", "HEAD"])?;
    let mut update = vec!["update-index", "--add", "--remove", "--"];
    update.extend(files.iter().map(String::as_str));
    git(root, Some(&index), &update)?;
    let tree = git(root, Some(&index), &["write-tree"])?;
    if tree == git(root, None, &["rev-parse", "HEAD^{tree}"])? {
        bail!("these files are the same as the last commit, so there is nothing to send");
    }
    let mut commit = Vec::new();
    // Someone who never told git their name still gets a commit.
    if git(root, None, &["config", "user.email"]).unwrap_or_default().is_empty() {
        commit.extend(["-c", "user.name=I", "-c", "user.email=i@localhost"]);
    }
    commit.extend(["commit-tree", tree.as_str(), "-p", head.as_str(), "-m", title]);
    if !body.trim().is_empty() {
        commit.extend(["-m", body]);
    }
    let commit = git(root, None, &commit)?;
    git(root, None, &["push", "origin", &format!("{commit}:refs/heads/{branch}")])?;
    Ok(Sent { branch: branch.to_string(), page: new_request_page(&remote, branch, title, body) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pull_request_says_what_teammates_said_about_the_run() {
        let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        assert_eq!(reviewed_words(&[], &[]), None);
        assert_eq!(reviewed_words(&names(&["Bob"]), &[]).as_deref(), Some("\nReviewed in I:\n- Accepted by Bob\n"));
        assert_eq!(
            reviewed_words(&names(&["Bob", "Carol", "Dan"]), &[]).as_deref(),
            Some("\nReviewed in I:\n- Accepted by Bob, Carol and Dan\n")
        );
        // Someone who asked for changes is named too, with their note on one line.
        assert_eq!(
            reviewed_words(&names(&["Bob"]), &[("Carol".to_string(), Some("the empty cart\n  isn't tested".to_string())), ("Dan".to_string(), None)]).as_deref(),
            Some("\nReviewed in I:\n- Accepted by Bob\n- Carol asked for changes: the empty cart isn't tested\n- Dan asked for changes\n")
        );
    }

    #[test]
    fn the_page_is_built_for_each_host_and_form_of_remote() {
        let page = |remote: &str| new_request_page(remote, "i/fix-cart-1a2b", "Fix the cart total", "Off by one.\n- shop/cart.py");
        assert_eq!(
            page("git@github.com:acme/shop.git").as_deref(),
            Some("https://github.com/acme/shop/compare/i/fix-cart-1a2b?expand=1&title=Fix%20the%20cart%20total&body=Off%20by%20one.%0A-%20shop%2Fcart.py")
        );
        assert!(page("https://github.com/acme/shop").unwrap().starts_with("https://github.com/acme/shop/compare/i/fix-cart-1a2b?"));
        assert!(page("https://someone@github.com/acme/shop.git").unwrap().starts_with("https://github.com/acme/shop/compare/"));
        assert!(page("ssh://git@github.acme.example:2222/acme/shop.git").unwrap().starts_with("https://github.acme.example/acme/shop/compare/"));
        assert!(page("git@gitlab.com:acme/group/shop.git").unwrap().starts_with("https://gitlab.com/acme/group/shop/-/merge_requests/new?merge_request%5Bsource_branch%5D=i/fix-cart-1a2b&"));
        assert!(page("https://bitbucket.org/acme/shop.git").unwrap().starts_with("https://bitbucket.org/acme/shop/pull-requests/new?source=i/fix-cart-1a2b&"));
        // A folder on this computer, or a host nobody knows: sent, no page.
        assert_eq!(page("/Users/someone/shop.git"), None);
        assert_eq!(page("git@code.acme.example:acme/shop.git"), None);
    }

    #[test]
    fn names_and_words_come_from_what_the_ai_said() {
        assert_eq!(branch_name("Fix the cart total (off by one)!", "1a2b"), "i/fix-the-cart-total-off-by-one-1a2b");
        assert_eq!(branch_name("  ", "1a2b"), "i/changes-1a2b");
        let files = vec!["shop/cart.py".to_string(), "tests/test_cart.py".to_string()];
        let (title, body) = title_and_body("## Fixed the cart total.\n\nThe sum skipped the last item.", &files);
        assert_eq!(title, "Fixed the cart total");
        assert!(body.starts_with("## Fixed the cart total.") && body.ends_with("Files:\n- shop/cart.py\n- tests/test_cart.py\n"));
        assert_eq!(title_and_body("", &files).0, "Change cart.py and 1 more");
        // One sentence, cut on a whole word when it runs long.
        let long = "`express_fee` is now at the end of `shop/shipping.py`. It returns 9 when `weight_kg` is 5 or less.";
        assert_eq!(title_and_body(long, &files).0, "express_fee is now at the end of shop/shipping.py");
        let longer = "Added a function that works out the express delivery fee from the weight of the order in kilograms and nothing else";
        assert_eq!(title_and_body(longer, &files).0, "Added a function that works out the express delivery fee from the weight");
    }

    #[test]
    fn a_run_goes_to_the_remote_as_a_branch_and_nothing_here_moves() {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin.git");
        let root = dir.path().join("shop");
        std::fs::create_dir_all(root.join("shop")).unwrap();
        let run = |at: &Path, args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(at)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.test"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        std::fs::create_dir_all(&origin).unwrap();
        run(&origin, &["init", "-q", "--bare"]);
        run(&root, &["init", "-q", "-b", "main"]);
        run(&root, &["config", "user.name", "t"]);
        run(&root, &["config", "user.email", "t@example.test"]);
        std::fs::write(root.join("shop/cart.py"), "total = 1\n").unwrap();
        std::fs::write(root.join("shop/old.py"), "gone soon\n").unwrap();
        std::fs::write(root.join("notes.txt"), "mine\n").unwrap();
        run(&root, &["add", "-A"]);
        run(&root, &["commit", "-qm", "Start"]);
        run(&root, &["remote", "add", "origin", origin.to_str().unwrap()]);

        // The run changed one file, made one and removed one. The person
        // has a change of their own, staged, that isn't the run's.
        std::fs::write(root.join("shop/cart.py"), "total = 2\n").unwrap();
        std::fs::write(root.join("shop/gift.py"), "wrap = 3\n").unwrap();
        std::fs::remove_file(root.join("shop/old.py")).unwrap();
        std::fs::write(root.join("notes.txt"), "mine, changed\n").unwrap();
        run(&root, &["add", "notes.txt"]);
        let before = run(&root, &["status", "--porcelain"]);
        let head = run(&root, &["rev-parse", "HEAD"]);

        let files = ["shop/cart.py", "shop/gift.py", "shop/old.py"].map(String::from);
        let sent = send_as_branch(&root, &files, "i/fix-cart-1a2b", "Fix the cart total", "Off by one.").unwrap();
        assert_eq!(sent, Sent { branch: "i/fix-cart-1a2b".to_string(), page: None });

        // On the remote: the branch, one commit on top of the start, with
        // the run's files and not the person's own change.
        assert_eq!(run(&origin, &["show", "i/fix-cart-1a2b:shop/cart.py"]), "total = 2");
        assert_eq!(run(&origin, &["show", "i/fix-cart-1a2b:shop/gift.py"]), "wrap = 3");
        assert_eq!(run(&origin, &["show", "i/fix-cart-1a2b:notes.txt"]), "mine");
        assert_eq!(run(&origin, &["ls-tree", "-r", "--name-only", "i/fix-cart-1a2b"]), "notes.txt\nshop/cart.py\nshop/gift.py");
        assert_eq!(run(&origin, &["log", "--format=%s", "i/fix-cart-1a2b"]), "Fix the cart total\nStart");
        // Here: the same branch, the same commit, the same changes waiting.
        assert_eq!(run(&root, &["rev-parse", "HEAD"]), head);
        assert_eq!(run(&root, &["branch", "--show-current"]), "main");
        assert_eq!(run(&root, &["status", "--porcelain"]), before);
        assert_eq!(run(&root, &["branch", "--list", "i/*"]), "");

        // Nothing new to say twice, and a project with no remote says so.
        std::fs::write(root.join("shop/cart.py"), "total = 1\n").unwrap();
        let same = send_as_branch(&root, &["shop/cart.py".to_string()], "i/again", "Again", "").unwrap_err();
        assert!(same.to_string().contains("nothing to send"), "{same}");
        run(&root, &["remote", "remove", "origin"]);
        let lonely = send_as_branch(&root, &files, "i/alone", "Alone", "").unwrap_err();
        assert!(lonely.to_string().contains("no remote called origin"), "{lonely}");
    }
}
