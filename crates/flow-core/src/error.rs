use crate::credits::{ChargeState, NextAction};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum FlowError {
    #[error("spend lockout active (--no-spend): {0}")]
    SpendLockout(String),

    #[error("credit cap exceeded: quoted {quoted} credits > max_credits {max_allowed}")]
    CreditCapExceeded { quoted: u32, max_allowed: u32 },

    #[error("insufficient credits on account {account}: need {needed}, available {available}")]
    InsufficientCredits {
        account: String,
        needed: u32,
        available: u32,
    },

    #[error("model not found or retired: {0}")]
    UnknownModel(String),

    #[error("authentication required: {0}")]
    AuthRequired(String),

    #[error("session lock held by another process (pid={pid})")]
    SessionLocked { pid: String },

    #[error("selector or protocol drift detected: {0}")]
    ProtocolDrift(String),

    #[error("upstream Flow error (charged={charged:?}): {message}")]
    Upstream {
        message: String,
        charged: ChargeState,
        next_action: NextAction,
    },

    #[error("media inspection failed: {0}")]
    VisionError(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

pub type FlowResult<T> = Result<T, FlowError>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructuredError {
    pub code: String,
    pub message: String,
    pub charged: ChargeState,
    pub next_action: NextAction,
}

impl FlowError {
    pub fn charge_state(&self) -> ChargeState {
        match self {
            FlowError::Upstream { charged, .. } => *charged,
            _ => ChargeState::No,
        }
    }

    pub fn next_action(&self) -> NextAction {
        match self {
            FlowError::AuthRequired(_) => NextAction::Reauth,
            FlowError::Upstream { next_action, .. } => *next_action,
            FlowError::SpendLockout(_)
            | FlowError::CreditCapExceeded { .. }
            | FlowError::UnknownModel(_)
            | FlowError::ProtocolDrift(_) => NextAction::Abort,
            FlowError::InsufficientCredits { .. } => NextAction::SwitchAccount,
            FlowError::SessionLocked { .. } => NextAction::Retry,
            FlowError::VisionError(_) | FlowError::Io(_) => NextAction::Retry,
        }
    }

    pub fn to_structured(&self) -> StructuredError {
        let code = match self {
            FlowError::SpendLockout(_) => "SPEND_LOCKOUT",
            FlowError::CreditCapExceeded { .. } => "CREDIT_CAP_EXCEEDED",
            FlowError::InsufficientCredits { .. } => "INSUFFICIENT_CREDITS",
            FlowError::UnknownModel(_) => "UNKNOWN_MODEL",
            FlowError::AuthRequired(_) => "AUTH_REQUIRED",
            FlowError::SessionLocked { .. } => "SESSION_LOCKED",
            FlowError::ProtocolDrift(_) => "PROTOCOL_DRIFT",
            FlowError::Upstream { .. } => "UPSTREAM_ERROR",
            FlowError::VisionError(_) => "VISION_ERROR",
            FlowError::Io(_) => "IO_ERROR",
        };
        StructuredError {
            code: code.to_string(),
            message: self.to_string(),
            charged: self.charge_state(),
            next_action: self.next_action(),
        }
    }
}
