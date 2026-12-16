//! Putting a project live from this computer.
//!
//! Every host has a command-line tool of its own that signs in on the host's
//! website and knows how to deploy. This finds which of them a project is
//! set up for, says the exact command, and whether the person is signed in.
//! I never sees a password or a key, and nothing here goes to a cloud
//! machine: the tool runs in the terminal, on this computer, after a click.

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

/// A host, and its own tool.
#[derive(Debug, PartialEq, Eq)]
pub struct Place {
    pub name: &'static str,
    /// The program its commands start with.
    pub tool: &'static str,
    /// The whole command that says who is signed in, without changing
    /// anything. Empty when there is none we can rely on: the tool then asks
    /// for itself.
    pub who: &'static [&'static str],
    /// Opens the host's own sign-in page in the browser.
    pub sign_in: &'static str,
    /// Where the tool is found, for someone who doesn't have it.
    pub get: &'static str,
}

const RAILWAY: Place = Place {
    name: "Railway",
    tool: "railway",
    who: &["railway", "whoami"],
    sign_in: "railway login",
    get: "https://docs.railway.com/cli",
};
const VERCEL: Place =
    Place { name: "Vercel", tool: "vercel", who: &["vercel", "whoami"], sign_in: "vercel login", get: "https://vercel.com/docs/cli" };
const NETLIFY: Place =
    Place { name: "Netlify", tool: "netlify", who: &[], sign_in: "netlify login", get: "https://docs.netlify.com/cli/get-started/" };
const FLY: Place = Place {
    name: "Fly.io",
    tool: "fly",
    who: &["fly", "auth", "whoami"],
    sign_in: "fly auth login",
    get: "https://fly.io/docs/flyctl/install/",
};
const CLOUDFLARE: Place = Place {
    name: "Cloudflare",
    tool: "npx",
    who: &[],
    sign_in: "npx wrangler login",
    get: "https://developers.cloudflare.com/workers/wrangler/install-and-update/",
};
const FIREBASE: Place =
    Place { name: "Firebase", tool: "firebase", who: &[], sign_in: "firebase login", get: "https://firebase.google.com/docs/cli" };
const AWS_SAM: Place = Place {
    name: "AWS",
    tool: "sam",
    who: &["aws", "sts", "get-caller-identity"],
    sign_in: "aws login",
    get: "https://docs.aws.amazon.com/serverless-application-model/latest/developerguide/install-sam-cli.html",
};
/// AWS through a tool that comes with the project: the sign-in is the AWS
/// tool's own.
const AWS: Place = Place {
    name: "AWS",
    tool: "aws",
    who: &["aws", "sts", "get-caller-identity"],
    sign_in: "aws login",
    get: "https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html",
};
const AZURE: Place = Place {
    name: "Azure",
    tool: "azd",
    who: &["azd", "auth", "login", "--check-status"],
    sign_in: "azd auth login",
    get: "https://learn.microsoft.com/azure/developer/azure-developer-cli/install-azd",
};
const GOOGLE: Place = Place {
    name: "Google Cloud",
    tool: "gcloud",
    who: &["gcloud", "auth", "list", "--filter=status:ACTIVE", "--format=value(account)"],
    sign_in: "gcloud auth login",
    get: "https://cloud.google.com/sdk/docs/install",
};
const SNOWFLAKE: Place = Place {
    name: "Snowflake",
    tool: "snow",
    who: &["snow", "connection", "test"],
    sign_in: "snow connection add --authenticator EXTERNALBROWSER",
    get: "https://docs.snowflake.com/en/developer-guide/snowflake-cli/installation/installation",
};
const TERRAFORM: Place =
    Place { name: "Terraform", tool: "terraform", who: &[], sign_in: "", get: "https://developer.hashicorp.com/terraform/install" };

/// What a person can ask their AI to set a project up for, when it isn't
/// set up for anything yet.
pub const OFFERED: [&str; 6] = ["Railway", "Vercel", "AWS", "Azure", "Google Cloud", "Snowflake"];

/// One way this project can go live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// `None`: the project's own deploy script, wherever that goes.
    pub place: Option<&'static Place>,
    /// Exactly what runs.
    pub command: String,
    /// The file that says so.
    pub because: &'static str,
}

impl Target {
    pub fn title(&self) -> String {
        match self.place {
            Some(place) => format!("Deploy to {}", place.name),
            None => "Deploy with this project's own script".to_string(),
        }
    }
}

/// The ways this project is set up to go live, the project's own script
/// first: whoever wrote it knows best. Only files in the project's main
/// folder count. Blocking.
pub fn targets(root: &Path) -> Vec<Target> {
    let there = |name: &str| root.join(name).is_file();
    let says = |name: &str, words: &str| {
        std::fs::metadata(root.join(name)).is_ok_and(|found| found.len() < 1_000_000)
            && std::fs::read_to_string(root.join(name)).is_ok_and(|text| text.contains(words))
    };
    let mut found: Vec<Target> = Vec::new();
    let mut add = |place: Option<&'static Place>, command: &str, because: &'static str| {
        if !found.iter().any(|target: &Target| target.command == command) {
            found.push(Target { place, command: command.to_string(), because });
        }
    };
    if std::fs::read_to_string(root.join("package.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .is_some_and(|package| package["scripts"]["deploy"].is_string())
    {
        let runner = if there("pnpm-lock.yaml") {
            "pnpm"
        } else if there("yarn.lock") {
            "yarn"
        } else if there("bun.lock") || there("bun.lockb") {
            "bun"
        } else {
            "npm"
        };
        add(None, &format!("{runner} run deploy"), "package.json");
    }
    if std::fs::read_to_string(root.join("Makefile")).is_ok_and(|text| text.lines().any(|line| line.starts_with("deploy:"))) {
        add(None, "make deploy", "Makefile");
    }
    for file in ["railway.json", "railway.toml"] {
        if there(file) {
            add(Some(&RAILWAY), "railway up", file);
        }
    }
    for file in ["vercel.json", ".vercel/project.json"] {
        if there(file) {
            add(Some(&VERCEL), "vercel --prod", file);
        }
    }
    if there("netlify.toml") {
        add(Some(&NETLIFY), "netlify deploy --prod", "netlify.toml");
    }
    if there("fly.toml") {
        add(Some(&FLY), "fly deploy", "fly.toml");
    }
    for file in ["wrangler.toml", "wrangler.json", "wrangler.jsonc"] {
        if there(file) {
            add(Some(&CLOUDFLARE), "npx wrangler deploy", file);
        }
    }
    if there("firebase.json") {
        add(Some(&FIREBASE), "firebase deploy", "firebase.json");
    }
    if there("cdk.json") {
        add(Some(&AWS), "npx cdk deploy", "cdk.json");
    }
    for file in ["template.yaml", "template.yml"] {
        if says(file, "AWS::Serverless") {
            // Without saved answers from before, SAM has to ask them.
            add(Some(&AWS_SAM), if there("samconfig.toml") { "sam build && sam deploy" } else { "sam build && sam deploy --guided" }, file);
        }
    }
    for file in ["serverless.yml", "serverless.yaml"] {
        if there(file) {
            add(Some(&AWS), "npx serverless deploy", file);
        }
    }
    if there("azure.yaml") {
        add(Some(&AZURE), "azd up", "azure.yaml");
    }
    // An App Engine file names its runtime; other tools use "app.yaml" too.
    if says("app.yaml", "runtime:") {
        add(Some(&GOOGLE), "gcloud app deploy", "app.yaml");
    }
    if says("snowflake.yml", "type: streamlit") {
        add(Some(&SNOWFLAKE), "snow streamlit deploy --replace", "snowflake.yml");
    } else if says("snowflake.yml", "type: application") {
        add(Some(&SNOWFLAKE), "snow app run", "snowflake.yml");
    }
    if there("main.tf") {
        // It shows its plan and asks for a "yes" of its own.
        add(Some(&TERRAFORM), "terraform init && terraform apply", "main.tf");
    }
    found
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ready {
    Yes,
    /// Its tool isn't on this computer.
    NoTool,
    SignedOut,
}

/// Whether a program of this name can be run on this computer.
fn is_here(tool: &str) -> bool {
    let endings: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat"] } else { &[""] };
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|folder| endings.iter().any(|ending| folder.join(format!("{tool}{ending}")).is_file())))
}

/// Whether `place`'s tool is here and somebody is signed in to it. What the
/// tool prints is read for that and goes nowhere. Blocking, for up to
/// `most`; a tool that takes longer is taken as ready, and asks for itself.
pub fn ready(place: &Place, root: &Path, most: Duration) -> Ready {
    if !is_here(place.tool) {
        return Ready::NoTool;
    }
    let [program, rest @ ..] = place.who else {
        return Ready::Yes;
    };
    let mut command = util::command::new_std_command(program);
    command.current_dir(root).args(rest).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return Ready::SignedOut;
    };
    let began = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if began.elapsed() < most => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                child.kill().ok();
                child.wait().ok();
                return Ready::Yes;
            }
        }
    }
    match child.wait_with_output() {
        // Some say "nobody" by printing nothing and ending well.
        Ok(output) if output.status.success() && !output.stdout.trim_ascii().is_empty() => Ready::Yes,
        _ => Ready::SignedOut,
    }
}

/// What to ask an AI for, to set a project up for a host.
pub fn set_up_task(host: &str) -> String {
    format!(
        "Set this project up to deploy to {host} with {host}'s own command-line tool. Add only the files it needs, put no keys or \
         passwords in them, and tell me in a few words what it will create there and what it may cost. Don't deploy it."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = folder.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        folder
    }

    fn commands(files: &[(&str, &str)]) -> Vec<String> {
        targets(project(files).path()).into_iter().map(|target| target.command).collect()
    }

    #[test]
    fn a_projects_own_files_say_where_it_deploys() {
        assert!(commands(&[("README.md", "# Shop"), ("template.yaml", "kind: something else"), ("app.yaml", "name: x")]).is_empty());
        assert_eq!(commands(&[("railway.json", "{}")]), ["railway up"]);
        assert_eq!(commands(&[("vercel.json", "{}"), (".vercel/project.json", "{}")]), ["vercel --prod"], "said once");
        assert_eq!(commands(&[("azure.yaml", "name: shop")]), ["azd up"]);
        assert_eq!(commands(&[("app.yaml", "runtime: python312")]), ["gcloud app deploy"]);
        assert_eq!(commands(&[("cdk.json", "{}")]), ["npx cdk deploy"]);
        let sam = ("template.yaml", "Transform: AWS::Serverless-2016-10-31");
        assert_eq!(commands(&[sam]), ["sam build && sam deploy --guided"]);
        assert_eq!(commands(&[sam, ("samconfig.toml", "")]), ["sam build && sam deploy"]);
        assert_eq!(commands(&[("snowflake.yml", "entities:\n  app:\n    type: streamlit\n")]), ["snow streamlit deploy --replace"]);
        assert_eq!(commands(&[("snowflake.yml", "entities:\n  app:\n    type: application\n")]), ["snow app run"]);
    }

    #[test]
    fn the_projects_own_script_comes_first() {
        let package = ("package.json", r#"{"scripts": {"deploy": "./ship.sh"}}"#);
        assert_eq!(commands(&[package, ("fly.toml", "")]), ["npm run deploy", "fly deploy"]);
        assert_eq!(commands(&[package, ("pnpm-lock.yaml", "")]), ["pnpm run deploy"]);
        assert!(commands(&[("package.json", r#"{"scripts": {"build": "x"}}"#)]).is_empty());
        assert!(commands(&[("package.json", "not json")]).is_empty());
        assert_eq!(commands(&[("Makefile", "build:\n\techo\ndeploy: build\n\techo\n")]), ["make deploy"]);
        let own = &targets(project(&[package]).path())[0];
        assert_eq!((own.place, own.because), (None, "package.json"));
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_tool_and_a_missing_sign_in_are_told_apart() {
        const fn place(tool: &'static str, who: &'static [&'static str]) -> Place {
            Place { name: "Test", tool, who, sign_in: "", get: "" }
        }
        let folder = project(&[]);
        let check = |place: &Place| ready(place, folder.path(), Duration::from_millis(600));
        assert_eq!(check(&place("no-such-tool-here", &["sh", "-c", "echo me"])), Ready::NoTool);
        assert_eq!(check(&place("sh", &["sh", "-c", "echo me@example.test"])), Ready::Yes);
        assert_eq!(check(&place("sh", &["sh", "-c", "echo please sign in; exit 1"])), Ready::SignedOut);
        // Ends well and names nobody.
        assert_eq!(check(&place("sh", &["sh", "-c", "exit 0"])), Ready::SignedOut);
        // Too slow to say: the tool asks for itself.
        assert_eq!(check(&place("sh", &["sh", "-c", "sleep 20"])), Ready::Yes);
        assert_eq!(check(&place("sh", &[])), Ready::Yes);
    }

    #[test]
    fn setting_up_never_asks_for_a_deploy_or_a_key() {
        for host in OFFERED {
            let task = set_up_task(host);
            assert!(task.contains(host) && task.contains("no keys") && task.ends_with("Don't deploy it."), "{task}");
        }
    }
}
