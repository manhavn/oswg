use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, header},
    response::{Html, IntoResponse},
    routing::get,
};
use oswg_core::{Config, diagnostics};
use std::sync::Arc;

#[derive(Clone)]
struct AppState {
    config: Arc<Config>,
}

pub async fn serve(host: &str, port: u16) -> anyhow::Result<()> {
    let config = Arc::new(Config::load()?);
    let state = AppState { config };
    let app = Router::new()
        .route("/", get(index))
        .route("/api/v1/health", get(health))
        .route("/api/v1/system", get(system))
        .route("/api/v1/diagnostics", get(diag))
        .with_state(state);
    let addr = format!("{}:{}", host, port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("OSWG listening on http://{}", addr);
    axum::serve(listener, app).await?;
    Ok(())
}

async fn index() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        Html(include_str!("../../../web/index.html")),
    )
}
async fn health() -> impl IntoResponse {
    Json(serde_json::json!({"status":"ok", "service":"oswg", "version": env!("CARGO_PKG_VERSION")}))
}
async fn system(State(state): State<AppState>) -> impl IntoResponse {
    Json(
        serde_json::json!({"hostname": state.config.system.hostname, "architecture": std::env::consts::ARCH, "network_mode": state.config.network.mode, "uplink": state.config.network.uplink, "bridge": state.config.network.bridge, "wifi_enabled": state.config.wifi.enabled}),
    )
}
async fn diag() -> impl IntoResponse {
    (StatusCode::OK, Json(diagnostics()))
}
