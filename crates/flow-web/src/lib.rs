use axum::{
    extract::State,
    response::{Html, IntoResponse},
    routing::{get, post},
    Json, Router,
};
use flow_auth::{sync_all_firefox_accounts, AccountRegistry};
use flow_core::SpendPolicy;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;
use tower_http::cors::CorsLayer;

const CONTROL_PLANE_HTML: &str = include_str!("control_plane.html");

#[derive(Clone)]
pub struct WebState {
    pub state_dir: PathBuf,
    pub policy: SpendPolicy,
}

pub fn build_router(state: Arc<WebState>) -> Router {
    Router::new()
        .route("/", get(index_handler))
        .route("/health", get(health_handler))
        .route("/api/accounts", get(list_accounts_handler))
        .route("/api/accounts/sync", post(sync_firefox_handler))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

async fn index_handler() -> Html<&'static str> {
    Html(CONTROL_PLANE_HTML)
}

async fn health_handler(State(state): State<Arc<WebState>>) -> impl IntoResponse {
    let reg = AccountRegistry::new(state.state_dir.clone()).ok();
    let data = reg.and_then(|r| r.load().ok());
    Json(json!({
        "status": "healthy",
        "server": "google-flow-obscura-mcp",
        "mcp_endpoint": "/mcp",
        "version": env!("CARGO_PKG_VERSION"),
        "active_account": data.as_ref().map(|d| d.active_account.clone()),
        "account_count": data.as_ref().map(|d| d.accounts.len()).unwrap_or(0),
        "no_spend": state.policy.no_spend,
        "default_max_credits": state.policy.default_max_credits,
    }))
}

async fn list_accounts_handler(State(state): State<Arc<WebState>>) -> impl IntoResponse {
    match AccountRegistry::new(state.state_dir.clone()).and_then(|r| r.load()) {
        Ok(data) => Json(json!(data)),
        Err(e) => Json(json!({ "error": e.to_structured() })),
    }
}

async fn sync_firefox_handler(State(state): State<Arc<WebState>>) -> impl IntoResponse {
    match sync_all_firefox_accounts(&state.state_dir).await {
        Ok(res) => Json(json!({
            "ok": true,
            "active_account": res.active_account,
            "synced_count": res.synced_accounts.len(),
            "accounts": res.synced_accounts,
            "message": format!("Synced {} Google account(s) from Firefox", res.synced_accounts.len())
        })),
        Err(e) => Json(json!({
            "ok": false,
            "message": e.to_string()
        })),
    }
}
