//! A native GitHub OAuth device-code flow for Copilot.
//!
//! Historically, Zed relied on the Copilot language server to perform the
//! OAuth flow and then read the resulting token out of the language server's
//! on-disk storage. That coupling was fragile. Instead, each Copilot provider
//! (agent and edit predictions) now drives this device-code flow itself and
//! stores the resulting token independently.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use futures::AsyncReadExt as _;
use gpui::BackgroundExecutor;
use http_client::{AsyncBody, HttpClient, Method, Request as HttpRequest};
use serde::{Deserialize, Serialize};

use crate::CopilotChatConfiguration;

/// I's own GitHub OAuth app: "I-IDE", owned by Info-stats-ai, made on
/// 19 December 2026 with Device Flow on. People see I on GitHub's sign-in
/// page, never another company's app. A build can name another app of its
/// own with `I_GITHUB_CLIENT_ID`. The id is public: it is sent in every
/// sign-in, and no client secret goes with it.
pub const GITHUB_COPILOT_CLIENT_ID: Option<&str> = match option_env!("I_GITHUB_CLIENT_ID") {
    Some(id) => Some(id),
    None => Some(I_GITHUB_APP),
};

const I_GITHUB_APP: &str = "Ov23liCzDFJlaYpGyXcN";

fn client_id() -> Result<&'static str> {
    GITHUB_COPILOT_CLIENT_ID.context("GitHub Copilot sign-in isn't set up in this build of I")
}

const DEVICE_CODE_SCOPE: &str = "read:user";
const DEVICE_CODE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// An in-progress device-code authorization. The user must visit
/// [`Self::verification_uri`] and enter [`Self::user_code`] to complete it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceFlow {
    pub user_code: String,
    pub verification_uri: String,
    device_code: String,
    interval: u64,
}

#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    #[serde(default = "default_interval")]
    interval: u64,
}

fn default_interval() -> u64 {
    5
}

#[derive(Deserialize)]
struct AccessTokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    error: Option<String>,
}

impl AccessTokenResponse {
    fn into_token(self) -> Option<CopilotToken> {
        Some(CopilotToken {
            access_token: self.access_token?,
            refresh_token: self.refresh_token.filter(|token| !token.is_empty()),
            expires_at: self.expires_in.map(|seconds| now_secs() + seconds),
        })
    }
}

/// A Copilot sign-in as GitHub hands it out. I's app has "Expire user access
/// tokens" on (GitHub's default, and the only choice for apps made after
/// 5 January 2027): the access token lasts about eight hours and comes with a
/// refresh token that gets a new one without asking the person again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopilotToken {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Seconds since 1970 when `access_token` runs out, when it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

/// How long before a token runs out it is renewed: a request started just
/// before the end must not be refused halfway.
const RENEW_BEFORE_SECS: u64 = 5 * 60;

impl CopilotToken {
    /// A token that never runs out, as given in `GH_COPILOT_TOKEN`.
    pub fn lasting(access_token: String) -> Self {
        Self { access_token, refresh_token: None, expires_at: None }
    }

    /// What the keychain holds: the token alone when it never runs out (as
    /// earlier versions kept it), else the whole sign-in as JSON.
    pub fn to_stored(&self) -> Vec<u8> {
        if self.refresh_token.is_none() && self.expires_at.is_none() {
            return self.access_token.clone().into_bytes();
        }
        serde_json::to_vec(self).unwrap_or_else(|_| self.access_token.clone().into_bytes())
    }

    pub fn from_stored(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?.trim();
        if text.is_empty() {
            return None;
        }
        if text.starts_with('{') {
            return serde_json::from_str(text).ok();
        }
        Some(Self::lasting(text.to_string()))
    }

    /// Whether to renew before using it: only a token that runs out, with a
    /// refresh token to renew it, and only near the end.
    pub fn renew_now(&self, now: u64) -> bool {
        self.refresh_token.is_some() && self.expires_at.is_some_and(|at| now + RENEW_BEFORE_SECS >= at)
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// What GitHub said to a renewal.
pub enum Renewal {
    Renewed(CopilotToken),
    /// GitHub won't renew this sign-in (it ran out, or was taken back): the
    /// person signs in again.
    Refused(String),
}

/// Gets a new access token with the refresh token, without the person. A
/// sign-in made with the device flow needs no client secret for this.
pub async fn renew_access_token(
    client: &Arc<dyn HttpClient>,
    configuration: &CopilotChatConfiguration,
    refresh_token: &str,
) -> Result<Renewal> {
    let body = form_encode(&[
        ("client_id", client_id()?),
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ]);
    let request = HttpRequest::builder()
        .method(Method::POST)
        .uri(configuration.access_token_url())
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(AsyncBody::from(body))?;
    let mut response = client.send(request).await?;
    let mut response_body = Vec::new();
    response.body_mut().read_to_end(&mut response_body).await?;
    anyhow::ensure!(
        response.status().is_success(),
        "GitHub didn't answer the Copilot renewal: {}",
        response.status()
    );
    let parsed: AccessTokenResponse = serde_json::from_slice(&response_body)
        .context("Failed to parse GitHub's answer to the Copilot renewal")?;
    let error = parsed.error.clone();
    Ok(match parsed.into_token() {
        Some(token) => Renewal::Renewed(token),
        None => Renewal::Refused(error.unwrap_or_else(|| "no token in GitHub's answer".to_string())),
    })
}

/// Begins a device-code authorization by requesting a user code from GitHub.
pub async fn request_device_code(
    client: &Arc<dyn HttpClient>,
    configuration: &CopilotChatConfiguration,
) -> Result<DeviceFlow> {
    let body = form_encode(&[("client_id", client_id()?), ("scope", DEVICE_CODE_SCOPE)]);

    let request = HttpRequest::builder()
        .method(Method::POST)
        .uri(configuration.device_code_url())
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(AsyncBody::from(body))?;

    let mut response = client.send(request).await?;
    anyhow::ensure!(
        response.status().is_success(),
        "GitHub device-code request failed: {}",
        response.status()
    );

    let mut body = Vec::new();
    response.body_mut().read_to_end(&mut body).await?;
    let parsed: DeviceCodeResponse =
        serde_json::from_slice(&body).context("Failed to parse GitHub device-code response")?;

    Ok(DeviceFlow {
        user_code: parsed.user_code,
        verification_uri: parsed.verification_uri,
        device_code: parsed.device_code,
        interval: parsed.interval.max(1),
    })
}

/// Polls GitHub until the user completes the device-code authorization,
/// returning the resulting sign-in.
pub async fn poll_for_access_token(
    client: &Arc<dyn HttpClient>,
    configuration: &CopilotChatConfiguration,
    device_flow: &DeviceFlow,
    executor: &BackgroundExecutor,
) -> Result<CopilotToken> {
    let mut interval = device_flow.interval;
    let body = form_encode(&[
        ("client_id", client_id()?),
        ("device_code", device_flow.device_code.as_str()),
        ("grant_type", DEVICE_CODE_GRANT_TYPE),
    ]);

    loop {
        executor.timer(Duration::from_secs(interval)).await;

        let request = HttpRequest::builder()
            .method(Method::POST)
            .uri(configuration.access_token_url())
            .header("Accept", "application/json")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(AsyncBody::from(body.clone()))?;

        let mut response = client.send(request).await?;
        let mut response_body = Vec::new();
        response.body_mut().read_to_end(&mut response_body).await?;

        let parsed: AccessTokenResponse = serde_json::from_slice(&response_body)
            .context("Failed to parse GitHub access-token response")?;

        let error = parsed.error.clone();
        if let Some(token) = parsed.into_token() {
            return Ok(token);
        }

        match error.as_deref() {
            Some("authorization_pending") => continue,
            // GitHub asks us to back off; increase the interval and keep polling.
            Some("slow_down") => interval += 5,
            Some("expired_token") => bail!("The Copilot sign-in code expired. Please try again."),
            Some("access_denied") => bail!("Copilot sign-in was cancelled."),
            Some(other) => bail!("Copilot sign-in failed: {other}"),
            None => bail!("Copilot sign-in failed: unexpected response from GitHub"),
        }
    }
}

fn form_encode(fields: &[(&str, &str)]) -> String {
    fields
        .iter()
        .map(|(key, value)| format!("{}={}", url_encode(key), url_encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn url_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_is_kept_whole_and_renewed_near_its_end() {
        // Kept as earlier versions kept it: the token alone.
        let lasting = CopilotToken::lasting("gho_old".to_string());
        assert_eq!(lasting.to_stored(), b"gho_old".to_vec());
        assert_eq!(CopilotToken::from_stored(b"gho_old\n"), Some(lasting.clone()));
        assert!(!lasting.renew_now(u64::MAX - RENEW_BEFORE_SECS));
        // One that runs out keeps its refresh token and its end.
        let expiring = CopilotToken { access_token: "ghu_a".into(), refresh_token: Some("ghr_b".into()), expires_at: Some(10_000) };
        assert_eq!(CopilotToken::from_stored(&expiring.to_stored()), Some(expiring.clone()));
        assert!(!expiring.renew_now(10_000 - RENEW_BEFORE_SECS - 1));
        assert!(expiring.renew_now(10_000 - RENEW_BEFORE_SECS));
        assert!(expiring.renew_now(20_000));
        assert_eq!(CopilotToken::from_stored(b""), None);
        // GitHub's answer: the eight hours count from now.
        let answer: AccessTokenResponse = serde_json::from_str(r#"{"access_token":"ghu_x","expires_in":28800,"refresh_token":"ghr_y","refresh_token_expires_in":15897600,"token_type":"bearer","scope":""}"#).unwrap();
        let token = answer.into_token().unwrap();
        assert_eq!(token.refresh_token.as_deref(), Some("ghr_y"));
        assert!(token.expires_at.unwrap() >= now_secs() + 28_000);
        let refused: AccessTokenResponse = serde_json::from_str(r#"{"error":"bad_refresh_token"}"#).unwrap();
        assert!(refused.into_token().is_none());
    }

    #[test]
    fn copilot_is_offered_with_its_own_app() {
        assert_eq!(GITHUB_COPILOT_CLIENT_ID, Some(option_env!("I_GITHUB_CLIENT_ID").unwrap_or(I_GITHUB_APP)));
        assert!(client_id().is_ok());
    }

    #[test]
    fn copilot_never_signs_in_as_another_companys_app() {
        // Zed's GitHub app; I used it by mistake once and GitHub showed
        // "Zed Industries wants to access your account".
        assert_ne!(GITHUB_COPILOT_CLIENT_ID, Some("6e3a0413e62d19d75ff1"));
        if GITHUB_COPILOT_CLIENT_ID.is_none() {
            assert!(client_id().is_err(), "no app of its own: no sign-in at all");
        }
    }
}
