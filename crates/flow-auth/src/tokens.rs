use regex::Regex;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::time::{SystemTime, UNIX_EPOCH};

pub const FLOW_ORIGIN: &str = "https://flow.google.com";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WizTokens {
    pub snlm0e: String,
    pub fdrfje: String,
    pub cfb2h: String,
    pub f_sid: String,
}

impl WizTokens {
    pub fn is_valid(&self) -> bool {
        self.snlm0e.len() > 5
    }
}

fn extract_key(html: &str, key: &str) -> Option<String> {
    let escaped = regex::escape(key);
    let patterns = [
        format!(r#""{escaped}"\s*:\s*"([^"]+)""#),
        format!(r#"'{escaped}'\s*:\s*'([^']+)'"#),
        format!(r#"&quot;{escaped}&quot;\s*:\s*&quot;([^&]+)&quot;"#),
    ];
    for pat in patterns {
        if let Ok(re) = Regex::new(&pat) {
            if let Some(caps) = re.captures(html) {
                if let Some(m) = caps.get(1) {
                    return Some(m.as_str().to_string());
                }
            }
        }
    }
    None
}

pub fn extract_wiz_tokens(html: &str) -> WizTokens {
    WizTokens {
        snlm0e: extract_key(html, "SNlM0e").unwrap_or_default(),
        fdrfje: extract_key(html, "FdrFJe").unwrap_or_default(),
        cfb2h: extract_key(html, "cfb2h").unwrap_or_default(),
        f_sid: extract_key(html, "FdrFJe").unwrap_or_default(),
    }
}

/// Generates Google's `SAPISIDHASH <timestamp>_<sha1>` Authorization header value.
pub fn compute_sapisidhash(sapisid: &str, origin: &str, timestamp_secs: Option<u64>) -> String {
    let ts = timestamp_secs.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    });
    let payload = format!("{ts} {sapisid} {origin}");
    let mut hasher = Sha1::new();
    hasher.update(payload.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("SAPISIDHASH {ts}_{digest}")
}
