//! claude.ai API. Cloudflare rejects ordinary TLS clients with a 403 challenge,
//! so requests go through wreq with Chrome's TLS and HTTP/2 fingerprint.

use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;
use wreq_util::Emulation;

pub enum ApiError {
    Auth(String),
    Other(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            ApiError::Auth(s) | ApiError::Other(s) => f.write_str(s),
        }
    }
}

pub struct Api {
    rt: tokio::runtime::Runtime,
    client: wreq::Client,
}

impl Api {
    pub fn new() -> Api {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let client = wreq::Client::builder()
            .emulation(Emulation::Chrome137)
            .timeout(Duration::from_secs(15))
            // IPv4: Cloudflare challenges some VPN IPv6 exits it lets through on IPv4.
            .local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
            .build()
            .unwrap();
        Api { rt, client }
    }

    fn get(&self, url: &str, cookie: &str) -> Result<Value, ApiError> {
        self.rt.block_on(async {
            let resp = self
                .client
                .get(url)
                .header("Cookie", format!("sessionKey={cookie}"))
                .header("Accept", "application/json, text/plain, */*")
                .header("Referer", "https://claude.ai/settings/usage")
                .header("Origin", "https://claude.ai")
                .send()
                .await
                .map_err(|e| ApiError::Other(e.to_string()))?;
            let code = resp.status().as_u16();
            if code == 401 || code == 403 {
                return Err(ApiError::Auth(format!(
                    "Authentication failed (HTTP {code}). Update your session cookie."
                )));
            }
            if code >= 400 {
                return Err(ApiError::Other(format!("HTTP {code}")));
            }
            let body = resp.bytes().await.map_err(|e| ApiError::Other(e.to_string()))?;
            serde_json::from_slice(&body).map_err(|e| ApiError::Other(format!("Invalid JSON response: {e}")))
        })
    }

    pub fn org_id(&self, cookie: &str) -> Result<String, ApiError> {
        let data = self.get("https://claude.ai/api/organizations", cookie)?;
        data.get(0)
            .and_then(|o| o["uuid"].as_str().or(o["id"].as_str()))
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| ApiError::Other("Could not detect organization ID from your account.".into()))
    }

    /// Subscription details: `next_charge_at`, `status`, `billing_interval`…
    pub fn subscription(&self, cookie: &str, org: &str) -> Result<Value, ApiError> {
        self.get(&format!("https://claude.ai/api/organizations/{org}/subscription_details"), cookie)
    }

    pub fn usage(&self, cookie: &str, org: &str) -> Result<Value, ApiError> {
        self.get(&format!("https://claude.ai/api/organizations/{org}/usage"), cookie)
    }
}
