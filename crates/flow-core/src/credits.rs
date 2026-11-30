use crate::error::{FlowError, FlowResult};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChargeState {
    Yes,
    No,
    Maybe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NextAction {
    Retry,
    Reauth,
    Reconcile,
    SwitchAccount,
    Abort,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CreditQuote {
    pub model_id: String,
    pub duration_secs: u32,
    pub resolution: String,
    pub estimated_credits: u32,
    pub is_billed: bool,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpendPolicy {
    pub no_spend: bool,
    pub default_max_credits: u32,
}

impl Default for SpendPolicy {
    fn default() -> Self {
        Self {
            no_spend: false,
            default_max_credits: 30,
        }
    }
}

impl SpendPolicy {
    pub fn authorize(
        &self,
        quote: &CreditQuote,
        override_max_credits: Option<u32>,
        available_credits: Option<(&str, u32)>,
    ) -> FlowResult<()> {
        if !quote.is_billed || quote.estimated_credits == 0 {
            return Ok(());
        }
        if self.no_spend {
            return Err(FlowError::SpendLockout(format!(
                "blocked {} ({} credits)",
                quote.model_id, quote.estimated_credits
            )));
        }
        let ceiling = override_max_credits.unwrap_or(self.default_max_credits);
        if quote.estimated_credits > ceiling {
            return Err(FlowError::CreditCapExceeded {
                quoted: quote.estimated_credits,
                max_allowed: ceiling,
            });
        }
        if let Some((acct, avail)) = available_credits {
            if quote.estimated_credits > avail {
                return Err(FlowError::InsufficientCredits {
                    account: acct.to_string(),
                    needed: quote.estimated_credits,
                    available: avail,
                });
            }
        }
        Ok(())
    }
}
