use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};

use anyhow::Result;
use credentials_provider::CredentialsProvider;
use futures::FutureExt as _;
use gpui::{App, AsyncApp, Global};
use release_channel::ReleaseChannel;

/// An environment variable whose presence indicates that the system keychain
/// should be used in development.
///
/// By default, running Zed in development uses the development credentials
/// provider. Setting this environment variable allows you to interact with the
/// system keychain (for instance, if you need to test something).
///
/// Only works in development. Setting this environment variable in other
/// release channels is a no-op.
static ZED_DEVELOPMENT_USE_KEYCHAIN: LazyLock<bool> = LazyLock::new(|| {
    std::env::var("ZED_DEVELOPMENT_USE_KEYCHAIN").is_ok_and(|value| !value.is_empty())
});

pub struct ZedCredentialsProvider(pub Arc<dyn CredentialsProvider>);

impl Global for ZedCredentialsProvider {}

/// Returns the global [`CredentialsProvider`].
pub fn init_global(cx: &mut App) {
    // The `CredentialsProvider` trait has `Send + Sync` bounds on it, so it
    // seems like this is a false positive from Clippy.
    #[allow(clippy::arc_with_non_send_sync)]
    let provider = new(cx);
    cx.set_global(ZedCredentialsProvider(provider));
}

pub fn global(cx: &App) -> Arc<dyn CredentialsProvider> {
    cx.try_global::<ZedCredentialsProvider>()
        .map(|provider| provider.0.clone())
        .unwrap_or_else(|| new(cx))
}

fn new(cx: &App) -> Arc<dyn CredentialsProvider> {
    let use_development_provider = match ReleaseChannel::try_global(cx) {
        Some(ReleaseChannel::Dev) => {
            // In development we default to using the development
            // credentials provider to avoid getting spammed by relentless
            // keychain access prompts.
            //
            // However, if the `ZED_DEVELOPMENT_USE_KEYCHAIN` environment
            // variable is set, we will use the actual keychain.
            !*ZED_DEVELOPMENT_USE_KEYCHAIN
        }
        Some(ReleaseChannel::Nightly | ReleaseChannel::Preview | ReleaseChannel::Stable) | None => {
            false
        }
    };

    if use_development_provider {
        Arc::new(DevelopmentCredentialsProvider::new())
    } else if use_local_file() {
        Arc::new(LocalFileCredentialsProvider::new())
    } else {
        Arc::new(KeychainCredentialsProvider)
    }
}

/// On macOS and Linux, I keeps sign-ins and API keys in a file only this
/// user can read, instead of the system keychain.
///
/// The macOS keychain ties each saved key to the exact app build that saved
/// it, so every update asked "allow access?" again, and one "Deny" meant the
/// sign-in, the Claude key and the last session were all forgotten on the next
/// launch. Linux keyrings are often missing or locked. Windows' Credential
/// Manager never prompts, so Windows keeps using it.
///
/// Set `I_USE_KEYCHAIN=1` to use the system keychain anyway.
fn use_local_file() -> bool {
    if std::env::var("I_USE_KEYCHAIN").is_ok_and(|value| !value.is_empty() && value != "0") {
        return false;
    }
    cfg!(any(target_os = "macos", target_os = "linux", target_os = "freebsd"))
}

/// Sign-ins and API keys in `credentials.json` in I's config folder,
/// readable only by this user (mode 0600), the way `gh`, the AWS CLI and
/// `ssh` keep theirs.
struct LocalFileCredentialsProvider {
    path: PathBuf,
}

impl LocalFileCredentialsProvider {
    fn new() -> Self {
        Self { path: paths::config_dir().join("credentials.json") }
    }

    fn load(&self) -> HashMap<String, (String, Vec<u8>)> {
        match std::fs::read(&self.path) {
            Ok(json) => serde_json::from_slice(&json).unwrap_or_else(|error| {
                log::error!("credentials file unreadable, starting empty: {error}");
                HashMap::default()
            }),
            Err(_) => HashMap::default(),
        }
    }

    fn save(&self, credentials: &HashMap<String, (String, Vec<u8>)>) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec(credentials)?;
        // Write next to it, lock it down, then swap it in: a crash mid-write
        // never leaves a half-written file or a moment where it's readable.
        let temporary = self.path.with_extension("json.tmp");
        {
            use std::io::Write as _;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
            file.write_all(&json)?;
            file.sync_all()?;
        }
        std::fs::rename(&temporary, &self.path)?;
        Ok(())
    }
}

impl CredentialsProvider for LocalFileCredentialsProvider {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        async move { Ok(self.load().get(url).cloned()) }.boxed_local()
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        async move {
            let mut credentials = self.load();
            credentials.insert(url.to_string(), (username.to_string(), password.to_vec()));
            self.save(&credentials)
        }
        .boxed_local()
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        async move {
            let mut credentials = self.load();
            if credentials.remove(url).is_some() {
                self.save(&credentials)?;
            }
            Ok(())
        }
        .boxed_local()
    }
}

/// A credentials provider that stores credentials in the system keychain.
struct KeychainCredentialsProvider;

impl CredentialsProvider for KeychainCredentialsProvider {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        async move { cx.update(|cx| cx.read_credentials(url)).await }.boxed_local()
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        async move {
            cx.update(move |cx| cx.write_credentials(url, username, password))
                .await
        }
        .boxed_local()
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        async move { cx.update(move |cx| cx.delete_credentials(url)).await }.boxed_local()
    }
}

/// A credentials provider that stores credentials in a local file.
///
/// This MUST only be used in development, as this is not a secure way of storing
/// credentials on user machines.
///
/// Its existence is purely to work around the annoyance of having to constantly
/// re-allow access to the system keychain when developing Zed.
struct DevelopmentCredentialsProvider {
    path: PathBuf,
}

impl DevelopmentCredentialsProvider {
    fn new() -> Self {
        let path = paths::config_dir().join("development_credentials");

        Self { path }
    }

    fn load_credentials(&self) -> Result<HashMap<String, (String, Vec<u8>)>> {
        let json = std::fs::read(&self.path)?;
        let credentials: HashMap<String, (String, Vec<u8>)> = serde_json::from_slice(&json)?;

        Ok(credentials)
    }

    fn save_credentials(&self, credentials: &HashMap<String, (String, Vec<u8>)>) -> Result<()> {
        let json = serde_json::to_string(credentials)?;
        std::fs::write(&self.path, json)?;

        Ok(())
    }
}

impl CredentialsProvider for DevelopmentCredentialsProvider {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        async move {
            Ok(self
                .load_credentials()
                .unwrap_or_default()
                .get(url)
                .cloned())
        }
        .boxed_local()
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        async move {
            let mut credentials = self.load_credentials().unwrap_or_default();
            credentials.insert(url.to_string(), (username.to_string(), password.to_vec()));

            self.save_credentials(&credentials)
        }
        .boxed_local()
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        async move {
            let mut credentials = self.load_credentials()?;
            credentials.remove(url);

            self.save_credentials(&credentials)
        }
        .boxed_local()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    async fn keys_survive_a_restart_and_only_you_can_read_them(cx: &mut gpui::TestAppContext) {
        let folder = std::env::temp_dir().join(format!("i-credentials-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let path = folder.join("credentials.json");
        let async_cx = cx.to_async();

        let first = LocalFileCredentialsProvider { path: path.clone() };
        first.write_credentials("https://api.anthropic.com", "Bearer", b"test-key", &async_cx).await.unwrap();
        first.write_credentials("https://i-ide.dev", "user-1", b"test-token", &async_cx).await.unwrap();

        // A fresh provider is what the next launch gets.
        let after_restart = LocalFileCredentialsProvider { path: path.clone() };
        assert_eq!(
            after_restart.read_credentials("https://api.anthropic.com", &async_cx).await.unwrap(),
            Some(("Bearer".to_string(), b"test-key".to_vec()))
        );
        after_restart.delete_credentials("https://api.anthropic.com", &async_cx).await.unwrap();
        assert_eq!(after_restart.read_credentials("https://api.anthropic.com", &async_cx).await.unwrap(), None);
        assert!(after_restart.read_credentials("https://i-ide.dev", &async_cx).await.unwrap().is_some());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "only this user may read the keys");
        }
        let _ = std::fs::remove_dir_all(&folder);
    }
}
