use chrono::Utc;
use flow_core::{FlowError, FlowResult};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountEntry {
    pub email: String,
    pub alias: String,
    pub status: String,
    pub cached_credits: Option<u32>,
    pub last_synced: String,
    pub cooldown_until_epoch: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountRegistryData {
    pub active_account: String,
    pub accounts: Vec<AccountEntry>,
}

pub struct AccountRegistry {
    base_dir: PathBuf,
}

impl AccountRegistry {
    pub fn new(base_dir: PathBuf) -> FlowResult<Self> {
        fs::create_dir_all(base_dir.join("profiles"))?;
        Ok(Self { base_dir })
    }

    fn accounts_file(&self) -> PathBuf {
        self.base_dir.join("accounts.json")
    }

    fn account_txt(&self) -> PathBuf {
        self.base_dir.join("account.txt")
    }

    pub fn load(&self) -> FlowResult<AccountRegistryData> {
        if self.accounts_file().exists() {
            let raw = fs::read_to_string(self.accounts_file())?;
            if let Ok(data) = serde_json::from_str::<AccountRegistryData>(&raw) {
                return Ok(data);
            }
        }
        let active = fs::read_to_string(self.account_txt())
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "default".into());
        let data = AccountRegistryData {
            active_account: active,
            accounts: Vec::new(),
        };
        self.save(&data)?;
        Ok(data)
    }

    pub fn save(&self, data: &AccountRegistryData) -> FlowResult<()> {
        fs::write(
            self.accounts_file(),
            serde_json::to_string_pretty(data).unwrap_or_default(),
        )?;
        fs::write(self.account_txt(), &data.active_account)?;
        Ok(())
    }

    pub fn upsert_account(&self, email: &str, cached_credits: Option<u32>) -> FlowResult<AccountRegistryData> {
        let mut data = self.load()?;
        let alias = email
            .split('@')
            .next()
            .unwrap_or("user")
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect::<String>();
        let now = Utc::now().to_rfc3339();
        if let Some(existing) = data.accounts.iter_mut().find(|a| a.email == email) {
            existing.status = "active".into();
            existing.last_synced = now;
            if cached_credits.is_some() {
                existing.cached_credits = cached_credits;
            }
        } else {
            data.accounts.push(AccountEntry {
                email: email.to_string(),
                alias,
                status: "active".into(),
                cached_credits,
                last_synced: now,
                cooldown_until_epoch: None,
            });
        }
        if data.active_account == "default" {
            data.active_account = email.to_string();
        }
        self.save(&data)?;
        Ok(data)
    }

    pub fn switch_account(&self, email_or_alias: &str) -> FlowResult<String> {
        let mut data = self.load()?;
        let target = data
            .accounts
            .iter()
            .find(|a| a.email == email_or_alias || a.alias == email_or_alias)
            .map(|a| a.email.clone())
            .ok_or_else(|| FlowError::AuthRequired(format!("Account not registered: {email_or_alias}")))?;
        data.active_account = target.clone();
        self.save(&data)?;
        Ok(target)
    }

    pub fn profile_dir(&self, email: &str) -> PathBuf {
        self.base_dir.join("profiles").join(email)
    }
}

/// Credit-aware account selector for automatic multi-account pooling.
pub struct AccountPool;

impl AccountPool {
    pub fn pick_eligible<'a>(accounts: &'a [AccountEntry], needed_credits: u32) -> Option<&'a AccountEntry> {
        let now_epoch = Utc::now().timestamp();
        accounts.iter().find(|a| {
            let not_cooling = a.cooldown_until_epoch.map(|t| t <= now_epoch).unwrap_or(true);
            let enough_credits = a.cached_credits.map(|c| c >= needed_credits).unwrap_or(true);
            not_cooling && enough_credits
        })
    }
}
