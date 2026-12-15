//! "Sign in with PlayStation": the PSN account behind pairing.
//!
//! Pairing needs the PSN account id of the user signed in on the console.
//! Rather than asking for it, StreamIt has the user sign in on Sony's own
//! page, the way the Remote Play app does:
//!
//! 1. Open [`authorize_url`] in a web view. Sony's page handles the
//!    password, two-step code and so on.
//! 2. Sony redirects to [`REDIRECT_URI`] with `?code=…`. The web view stops
//!    there and [`code_from_redirect`] reads the code.
//! 3. [`exchange_code`] turns it into an access token.
//! 4. [`account_info`] returns the account id, online name and region.
//!
//! Nothing is sent anywhere but Sony.

use serde::Deserialize;
use url::Url;

use crate::constants::PsnOauthClient;

/// Sony's sign-in page.
pub const AUTHORIZE_URL: &str = "https://ca.account.sony.com/api/v1/oauth/authorize";
/// Sony's token endpoint.
pub const TOKEN_URL: &str = "https://auth.api.sonyentertainmentnetwork.com/2.0/oauth/token";
/// The signed-in account's id, online name and region.
pub const ACCOUNT_INFO_URL: &str = "https://vl.api.np.km.playstation.net/vl/api/v1/s2s/users/me/info";
/// Where Sony sends the browser back with the code. Never actually loaded:
/// the web view stops on reaching it.
pub const REDIRECT_URI: &str = "https://remoteplay.dl.playstation.net/remoteplay/redirect";
/// The device type the Remote Play app declares.
pub const DEVICE_TYPE: &str = "PC_APP";
/// The scopes the Remote Play app asks for.
pub const SCOPES: &str = "psn:clientapp referenceDataService:countryConfig.read \
    pushNotification:webSocket.desktop.connect sessionManager:remotePlaySession.system.update \
    sbahn:pc.telemetry.publish";

/// This PC's device id for sign-in: a fixed prefix and the 16-byte machine
/// id in lower-case hex. The sign-in and the token exchange must carry the
/// same one.
pub fn device_id(machine_id: &[u8; 16]) -> String {
    let hex: String = machine_id.iter().map(|b| format!("{b:02x}")).collect();
    format!("0000000700410080{hex}")
}

/// The URL that opens Sony's sign-in page. `locale` like `en_US`.
pub fn authorize_url(client: &PsnOauthClient, device_id: &str, locale: &str) -> String {
    let mut url = Url::parse(AUTHORIZE_URL).expect("constant URL");
    url.query_pairs_mut()
        .append_pair("service_entity", "urn:service-entity:psn")
        .append_pair("response_type", "code")
        .append_pair("client_id", &client.client_id)
        .append_pair("redirect_uri", REDIRECT_URI)
        .append_pair("scope", SCOPES)
        .append_pair("device_type", DEVICE_TYPE)
        .append_pair("duid", device_id)
        // Compact page styling for a small window, and always ask.
        .append_pair("smcid", "remoteplay")
        .append_pair("ui", "pr")
        .append_pair("prompt", "always")
        .append_pair("request_locale", locale);
    url.into()
}

/// The authorization code, if `url` is the redirect back from Sign-in.
/// Matches scheme, host and path exactly, so no other page is mistaken for
/// it.
pub fn code_from_redirect(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let expected = Url::parse(REDIRECT_URI).ok()?;
    if url.scheme() != expected.scheme()
        || url.host_str() != expected.host_str()
        || url.path().trim_end_matches('/') != expected.path().trim_end_matches('/')
    {
        return None;
    }
    url.query_pairs().find(|(k, _)| k == "code").map(|(_, v)| v.into_owned()).filter(|c| !c.is_empty())
}

/// Whether `url` is the redirect at all (with or without a code), so the
/// web view can stop there even when Sony reports an error instead.
pub fn is_redirect(url: &str) -> bool {
    url.starts_with(REDIRECT_URI)
}

/// Why sign-in failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PsnError {
    #[error("sign-in is not available in this build (no PSN sign-in client)")]
    NotConfigured,
    #[error("Sony refused the request ({status})")]
    Refused { status: u16 },
    #[error("network error: {0}")]
    Network(String),
    #[error("Sony's reply could not be read")]
    BadReply,
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: String,
}

/// The signed-in account.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PsnAccount {
    /// The numeric account id pairing sends.
    pub account_id: String,
    /// The online name, to show the user who signed in.
    pub online_id: String,
    #[serde(default)]
    pub region: String,
}

fn http() -> Result<reqwest::blocking::Client, PsnError> {
    reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| PsnError::Network(e.to_string()))
}

/// Exchanges the code from the redirect for an access token.
pub fn exchange_code(client: &PsnOauthClient, code: &str, device_id: &str) -> Result<String, PsnError> {
    let response = http()?
        .post(TOKEN_URL)
        .basic_auth(&client.client_id, Some(&client.client_secret))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", REDIRECT_URI),
            ("device_type", DEVICE_TYPE),
            ("duid", device_id),
        ])
        .send()
        .map_err(|e| PsnError::Network(e.to_string()))?;
    if !response.status().is_success() {
        return Err(PsnError::Refused { status: response.status().as_u16() });
    }
    response.json::<TokenReply>().map(|t| t.access_token).map_err(|_| PsnError::BadReply)
}

/// The account the access token belongs to.
pub fn account_info(access_token: &str) -> Result<PsnAccount, PsnError> {
    let response = http()?
        .get(ACCOUNT_INFO_URL)
        .bearer_auth(access_token)
        .send()
        .map_err(|e| PsnError::Network(e.to_string()))?;
    if !response.status().is_success() {
        return Err(PsnError::Refused { status: response.status().as_u16() });
    }
    response.json::<PsnAccount>().map_err(|_| PsnError::BadReply)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> PsnOauthClient {
        PsnOauthClient { client_id: "test-client".into(), client_secret: "test-secret".into() }
    }

    #[test]
    fn the_device_id_is_the_prefix_and_machine_id() {
        let id = device_id(&[0xab; 16]);
        assert_eq!(id.len(), 48);
        assert!(id.starts_with("0000000700410080abab"));
    }

    #[test]
    fn the_sign_in_url_carries_the_client_device_and_redirect() {
        let url = Url::parse(&authorize_url(&client(), "dev123", "en_US")).unwrap();
        assert_eq!(url.host_str(), Some("ca.account.sony.com"));
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["client_id"], "test-client");
        assert_eq!(q["redirect_uri"], REDIRECT_URI);
        assert_eq!(q["duid"], "dev123");
        assert_eq!(q["response_type"], "code");
        assert!(q["scope"].contains("psn:clientapp"));
        assert!(!url.as_str().contains("test-secret"), "the secret never goes to the browser");
    }

    #[test]
    fn only_the_real_redirect_yields_a_code() {
        assert_eq!(code_from_redirect(&format!("{REDIRECT_URI}?code=v3.ABC&cid=1")), Some("v3.ABC".into()));
        assert_eq!(code_from_redirect(&format!("{REDIRECT_URI}/?code=xyz")), Some("xyz".into()));
        assert_eq!(code_from_redirect(&format!("{REDIRECT_URI}?error=access_denied")), None);
        assert!(is_redirect(&format!("{REDIRECT_URI}?error=access_denied")));
        assert_eq!(code_from_redirect("https://evil.example/remoteplay/redirect?code=x"), None);
        assert_eq!(code_from_redirect("https://remoteplay.dl.playstation.net/other?code=x"), None);
        assert_eq!(code_from_redirect("http://remoteplay.dl.playstation.net/remoteplay/redirect?code=x"), None);
    }

    #[test]
    fn account_replies_parse() {
        let a: PsnAccount = serde_json::from_str(r#"{"accountId":"1234567890123456789","onlineId":"player","region":"us"}"#).unwrap();
        assert_eq!(a.account_id, "1234567890123456789");
        assert_eq!(a.online_id, "player");
    }
}
