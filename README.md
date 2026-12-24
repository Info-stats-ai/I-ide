# I-IDE

[![Download](https://img.shields.io/badge/download-Mac%20%7C%20Windows%20%7C%20Linux-2ea44f)](https://i-ide.dev/download)
[![Docs](https://img.shields.io/badge/docs-i--ide.dev-blue)](https://i-ide.dev/docs)
[![License](https://img.shields.io/badge/license-GPL--3.0-blue)](./LICENSE-GPL)

Welcome to I-IDE, or I for short. It is a code editor where you, your team and everyone's AI work on the same code at the same time.

![A team session in I-IDE, with the project's files on the left, the team's activity in the middle and your own AI on the right](https://i-ide.dev/docs/img/window.jpg)

## Why we made it

AI coding tools are built for one person. When a team uses them, each AI works alone. Two of them rewrite the same function. One changes how a function is called and breaks a teammate's code. Nobody notices until it is time to merge.

In I, the whole team works in one live project. You start a session and send your teammates a six-character code. From then on everyone has the same files, and every AI knows what the others are doing.

## What it does

- **Changes arrive on their own.** When you save, your teammates have the change a moment later. There is nothing to push or pull.
- **AIs stay out of each other's way.** An AI reserves a function before it changes it. If another AI wants the same function, it works on something else first.
- **You hear when something breaks.** If a change no longer fits code that a teammate looks after, they are told right away.
- **You can see the whole team.** Who is in the session, what each person's AI is doing, and which files have changed.
- **Chat, tasks and history sit next to your code.** Every version that reaches the team is kept.
- **Everyone brings their own AI.** GitHub Copilot's free plan works, and so does your own Claude or OpenAI key. Claude Code and Codex can join a session too.

When you work alone, I is a fast editor with an AI beside you. It is built on [Zed](https://github.com/zed-industries/zed), so languages, Git, the terminal, debugging, extensions and themes work the way you expect.

## Install

I is free. It runs on macOS (Apple silicon), Windows (x64) and Linux (x86_64).

Get the installer from the [download page](https://i-ide.dev/download), or paste one line into a terminal.

On macOS and Linux:

```sh
curl -fsSL https://i-ide.dev/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://i-ide.dev/install.ps1 | iex
```

## Try it with a teammate

1. Open your project and start a session.
2. Send your teammate the six-character code, and approve them when they ask to join.
3. Each of you asks your own AI for a change in the same file. Watch the chat when both want the same function.

The [tutorial](https://i-ide.dev/docs/tutorial) goes through this step by step.

What you share in a session goes through our server. [Security and data](https://i-ide.dev/docs/security) says what is kept and what is not.

## Docs

- [Getting started](https://i-ide.dev/docs/getting-started)
- [Set up your AI](https://i-ide.dev/docs/ai-setup)
- [Syncing and merging](https://i-ide.dev/docs/live-editing)
- [Function claims](https://i-ide.dev/docs/claims)
- [Using Claude Code as a team](https://i-ide.dev/docs/claude-code-for-teams)
- [Everything else](https://i-ide.dev/docs)

## Build it yourself

Set up your computer as Zed's guide for [macOS](./docs/src/development/macos.md), [Linux](./docs/src/development/linux.md) or [Windows](./docs/src/development/windows.md) describes, then:

```sh
script/generate-licenses   # on Windows: script/generate-licenses.ps1
ZED_RELEASE_CHANNEL=stable cargo build --release -p i-ide
```

`script/package-tester-mac`, `script/package-tester-linux` and `script/package-tester-windows.ps1` turn the build into the installers we hand out.

Team sessions run through I-IDE's server, which is a separate program and isn't in this repository.

## Feedback and contributing

Found a bug, or something that confused you? [Open an issue](https://github.com/Info-stats-ai/I-ide/issues) or [tell us here](https://i-ide.dev/feedback).

Pull requests are welcome. Most of what I adds to Zed is in [`crates/blueprint_panel`](./crates/blueprint_panel), so that is a good place to start reading.

## Built on Zed

I-IDE is a modified version of [Zed](https://github.com/zed-industries/zed), the open-source editor by Zed Industries, Inc. It has been changed since October 2026, and this repository's history shows every change.

I-IDE is a separate project. Zed Industries doesn't make, endorse or support it, so please report I-IDE's problems to us and not to them.

## License

I-IDE is free software under the [GNU General Public License](./LICENSE-GPL), version 3 or later. Some parts are under the [Apache License 2.0](./LICENSE-APACHE), where their `Cargo.toml` says so. You can use, change and share it under those terms. It comes without any warranty.

The licenses of the third-party code it includes are in the app, under "View Dependency Licenses" in the Help menu.
