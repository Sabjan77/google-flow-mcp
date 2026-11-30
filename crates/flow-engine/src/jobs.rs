use crate::transport::{FlowTransport, GenerateVideoRequest, OperationHandle};
use chrono::Utc;
use flow_core::{ChargeState, CreditQuote, FlowError, FlowResult, ModelCatalog, SpendPolicy};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct JobRecord {
    pub job_id: String,
    pub operation_id: Option<String>,
    pub idempotency_key: Option<String>,
    pub status: JobStatus,
    pub quote: CreditQuote,
    pub charged: ChargeState,
    pub created_at: String,
    pub updated_at: String,
    pub local_clip_path: Option<String>,
    pub error: Option<String>,
}

/// Idempotent job manager enforcing SpendPolicy before any billed transport call.
pub struct JobManager {
    transport: Arc<dyn FlowTransport>,
    catalog: ModelCatalog,
    policy: SpendPolicy,
    jobs: Arc<RwLock<HashMap<String, JobRecord>>>,
}

impl JobManager {
    pub fn new(transport: Arc<dyn FlowTransport>, catalog: ModelCatalog, policy: SpendPolicy) -> Self {
        Self {
            transport,
            catalog,
            policy,
            jobs: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn quote_video(&self, model: &str, duration_secs: u32, resolution: &str) -> FlowResult<CreditQuote> {
        self.catalog.quote(model, duration_secs, resolution)
    }

    /// Runs all pre-flight spend/idempotency guardrails synchronously, then spawns the
    /// transport call in a background Tokio task and returns `job_id` immediately (<10ms)
    /// so remote MCP/Cloudflare HTTP clients never hit 60s request timeouts.
    pub async fn submit_video_async(
        &self,
        req: GenerateVideoRequest,
        account_balance: Option<(&str, u32)>,
    ) -> FlowResult<JobRecord> {
        // Idempotency guard: never double-bill an identical key
        if let Some(key) = &req.idempotency_key {
            let guard = self.jobs.read().await;
            if let Some(existing) = guard.values().find(|j| j.idempotency_key.as_deref() == Some(key)) {
                return Ok(existing.clone());
            }
        }

        let quote = self.catalog.quote(&req.model, req.duration_secs, "720p")?;
        self.policy.authorize(&quote, req.max_credits, account_balance)?;

        let job_id = format!("job_{}", Uuid::new_v4().simple());
        let now = Utc::now().to_rfc3339();
        let initial = JobRecord {
            job_id: job_id.clone(),
            operation_id: None,
            idempotency_key: req.idempotency_key.clone(),
            status: JobStatus::Running,
            quote,
            charged: ChargeState::Maybe,
            created_at: now.clone(),
            updated_at: now,
            local_clip_path: None,
            error: None,
        };
        self.jobs.write().await.insert(job_id.clone(), initial.clone());

        let transport = self.transport.clone();
        let jobs = self.jobs.clone();
        let jid = job_id.clone();
        tokio::spawn(async move {
            let result = transport.submit_video(&req).await;
            let mut guard = jobs.write().await;
            if let Some(rec) = guard.get_mut(&jid) {
                if rec.status == JobStatus::Cancelled {
                    return;
                }
                rec.updated_at = Utc::now().to_rfc3339();
                match result {
                    Ok(op) => {
                        rec.operation_id = Some(op.operation_id);
                        rec.status = if op.status == "completed" {
                            JobStatus::Completed
                        } else {
                            JobStatus::Running
                        };
                        rec.charged = ChargeState::Yes;
                        rec.local_clip_path = op
                            .asset
                            .as_ref()
                            .and_then(|a| a.local_path.as_ref())
                            .map(|p| p.to_string_lossy().to_string());
                        rec.error = None;
                    }
                    Err(err) => {
                        rec.status = JobStatus::Failed;
                        rec.charged = err.charge_state();
                        rec.error = Some(err.to_string());
                    }
                }
            }
        });

        Ok(initial)
    }

    pub async fn submit_video_guarded(
        &self,
        req: &GenerateVideoRequest,
        account_balance: Option<(&str, u32)>,
    ) -> FlowResult<JobRecord> {
        // Idempotency guard: never double-bill an identical key
        if let Some(key) = &req.idempotency_key {
            let guard = self.jobs.read().await;
            if let Some(existing) = guard.values().find(|j| j.idempotency_key.as_deref() == Some(key)) {
                return Ok(existing.clone());
            }
        }

        let quote = self.catalog.quote(&req.model, req.duration_secs, "720p")?;
        self.policy.authorize(&quote, req.max_credits, account_balance)?;

        let job_id = format!("job_{}", Uuid::new_v4().simple());
        let now = Utc::now().to_rfc3339();

        // Single-shot submission — strictly NO automatic retries on billed calls.
        match self.transport.submit_video(req).await {
            Ok(op) => {
                let is_done = op.status == "completed";
                let local_path = op
                    .asset
                    .as_ref()
                    .and_then(|a| a.local_path.as_ref())
                    .map(|p| p.to_string_lossy().to_string());
                let rec = JobRecord {
                    job_id: job_id.clone(),
                    operation_id: Some(op.operation_id),
                    idempotency_key: req.idempotency_key.clone(),
                    status: if is_done { JobStatus::Completed } else { JobStatus::Running },
                    quote,
                    charged: ChargeState::Yes,
                    created_at: now.clone(),
                    updated_at: now,
                    local_clip_path: local_path,
                    error: None,
                };
                self.jobs.write().await.insert(job_id, rec.clone());
                Ok(rec)
            }
            Err(err) => {
                let rec = JobRecord {
                    job_id: job_id.clone(),
                    operation_id: None,
                    idempotency_key: req.idempotency_key.clone(),
                    status: JobStatus::Failed,
                    quote,
                    charged: err.charge_state(),
                    created_at: now.clone(),
                    updated_at: now,
                    local_clip_path: None,
                    error: Some(err.to_string()),
                };
                self.jobs.write().await.insert(job_id, rec);
                Err(err)
            }
        }
    }

    pub async fn get_job(&self, job_id: &str) -> Option<JobRecord> {
        self.jobs.read().await.get(job_id).cloned()
    }

    pub async fn cancel_job(&self, job_id: &str) -> FlowResult<JobRecord> {
        let mut guard = self.jobs.write().await;
        let rec = guard
            .get_mut(job_id)
            .ok_or_else(|| FlowError::VisionError(format!("Unknown job_id: {job_id}")))?;
        rec.status = JobStatus::Cancelled;
        rec.updated_at = Utc::now().to_rfc3339();
        Ok(rec.clone())
    }

    pub async fn poll_and_update(&self, job_id: &str) -> FlowResult<Option<OperationHandle>> {
        let op_id = {
            let guard = self.jobs.read().await;
            guard.get(job_id).and_then(|j| j.operation_id.clone())
        };
        if let Some(id) = op_id {
            let handle = self.transport.poll_operation(&id).await?;
            return Ok(Some(handle));
        }
        Ok(None)
    }
}
