> [!IMPORTANT]
> Remove this line to confirm you've reviewed this PR before submitting.

# I-IDE

I-IDE (I for short) is a code editor where you, your team and everyone's AI work on the same code at the same time.

- [Download](https://i-ide.dev/download)
- [Docs](https://i-ide.dev/docs)
- [Tell us what breaks](https://i-ide.dev/feedback)

## Built on Zed

I-IDE is a modified version of [Zed](https://github.com/zed-industries/zed), the open-source editor by Zed Industries, Inc. It has been changed since October 2026, and this repository's history shows every change. Most of what I-IDE adds is in [`crates/blueprint_panel`](./crates/blueprint_panel).

I-IDE is a separate project. Zed Industries doesn't make, endorse or support it, so please report I-IDE's problems to us and not to them.

## Build it yourself

Set up your computer as Zed's guide for [macOS](./docs/src/development/macos.md), [Linux](./docs/src/development/linux.md) or [Windows](./docs/src/development/windows.md) describes, then:

```sh
script/generate-licenses   # on Windows: script/generate-licenses.ps1
ZED_RELEASE_CHANNEL=stable cargo build --release -p i-ide
```

`script/package-tester-mac`, `script/package-tester-linux` and `script/package-tester-windows.ps1` turn the build into the installers we hand out.

Team sessions run through I-IDE's server, which is a separate program and isn't in this repository.

## License

I-IDE is free software under the [GNU General Public License](./LICENSE-GPL), version 3 or later. Some parts are under the [Apache License 2.0](./LICENSE-APACHE), where their `Cargo.toml` says so. You can use, change and share it under those terms. It comes without any warranty.

The licenses of the third-party code it includes are in the app, under "View Dependency Licenses" in the Help menu.
