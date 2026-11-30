use async_trait::async_trait;
use flow_core::{
    AspectRatio, ChargeState, FlowError, FlowResult, ModelCatalog, NextAction, SpendPolicy,
};
use flow_engine::{
    CreditBalance, EditClipV2vRequest, ExtendClipRequest, FlowAsset, FlowProject, FlowTransport,
    GenerateImageRequest, GenerateVideoRequest, JobManager, OperationHandle,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct FailingBilledTransport {
    calls: AtomicUsize,
}

#[async_trait]
impl FlowTransport for FailingBilledTransport {
    async fn fetch_model_catalog(&self) -> FlowResult<ModelCatalog> { Ok(ModelCatalog::default()) }
    async fn get_credits(&self, account: &str) -> FlowResult<CreditBalance> {
        Ok(CreditBalance { account: account.into(), remaining_credits: 100, daily_free_remaining: Some(50), tier: "test".into() })
    }
    async fn list_projects(&self) -> FlowResult<Vec<FlowProject>> { Ok(vec![]) }
    async fn create_project(&self, title: &str) -> FlowResult<FlowProject> {
        Ok(FlowProject { project_id: "p1".into(), title: title.into(), clip_count: 0, updated_at: "".into() })
    }
    async fn list_assets(&self, _: &str) -> FlowResult<Vec<FlowAsset>> { Ok(vec![]) }
    async fn submit_video(&self, _: &GenerateVideoRequest) -> FlowResult<OperationHandle> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(FlowError::Upstream {
            message: "HTTP 502 after submit".into(),
            charged: ChargeState::Maybe,
            next_action: NextAction::Reconcile,
        })
    }
    async fn submit_image(&self, _: &GenerateImageRequest) -> FlowResult<OperationHandle> { unreachable!() }
    async fn submit_extend(&self, _: &ExtendClipRequest) -> FlowResult<OperationHandle> { unreachable!() }
    async fn submit_v2v_edit(&self, _: &EditClipV2vRequest) -> FlowResult<OperationHandle> { unreachable!() }
    async fn poll_operation(&self, id: &str) -> FlowResult<OperationHandle> {
        Ok(OperationHandle { operation_id: id.into(), status: "done".into(), progress_pct: 100, asset: None })
    }
    async fn upscale_clip(&self, _: &str, _: &str) -> FlowResult<OperationHandle> { unreachable!() }
    async fn download_asset(&self, _: &str, _: &PathBuf) -> FlowResult<String> { Ok("deadbeef".into()) }
}

#[tokio::test]
async fn never_auto_retries_billed_5xx_and_blocks_over_cap_before_transport() {
    let transport = Arc::new(FailingBilledTransport { calls: AtomicUsize::new(0) });
    let mgr = JobManager::new(
        transport.clone(),
        ModelCatalog::default(),
        SpendPolicy { no_spend: false, default_max_credits: 30 },
    );

    // 1. Over credit cap (45 > 30) must fail BEFORE touching transport
    let big_req = GenerateVideoRequest {
        project_id: "p1".into(),
        prompt: "cinematic drone shot".into(),
        model: "omni-1.2".into(),
        duration_secs: 15,
        aspect_ratio: AspectRatio::Landscape16x9,
        start_frame_path: None,
        end_frame_path: None,
        ingredient_paths: vec![],
        camera_move: None,
        seed: None,
        max_credits: None,
        idempotency_key: Some("k1".into()),
    };
    assert!(matches!(mgr.submit_video_guarded(&big_req, Some(("u@g.com", 100))).await, Err(FlowError::CreditCapExceeded { .. })));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);

    // 2. Under cap (15 <= 30) hits transport ONCE, returns ChargeState::Maybe, zero auto-retries
    let ok_req = GenerateVideoRequest { duration_secs: 5, idempotency_key: Some("k2".into()), ..big_req.clone() };
    let err = mgr.submit_video_guarded(&ok_req, Some(("u@g.com", 100))).await.unwrap_err();
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
    assert_eq!(err.charge_state(), ChargeState::Maybe);
    assert_eq!(err.next_action(), NextAction::Reconcile);

    // 3. Async mode rejects over-cap synchronously BEFORE spawning, and returns Running immediately when valid
    assert!(matches!(mgr.submit_video_async(big_req, Some(("u@g.com", 100))).await, Err(FlowError::CreditCapExceeded { .. })));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);

    let async_req = GenerateVideoRequest { idempotency_key: Some("k3".into()), ..ok_req };
    let rec = mgr.submit_video_async(async_req, Some(("u@g.com", 100))).await.unwrap();
    assert_eq!(rec.status, flow_engine::JobStatus::Running);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let polled = mgr.get_job(&rec.job_id).await.unwrap();
    assert_eq!(polled.status, flow_engine::JobStatus::Failed);
    assert_eq!(polled.charged, ChargeState::Maybe);
    assert_eq!(transport.calls.load(Ordering::SeqCst), 2);
}
