mod manage;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{StatusCode, header},
    middleware,
    response::{Html, IntoResponse},
    routing::get,
};
use oswg_core::{Config, diagnostics};
use std::sync::Arc;

#[derive(Clone)]
struct AppState {
    config: Arc<Config>,
    management: Arc<manage::Management>,
}

pub async fn serve(host: &str, port: u16) -> anyhow::Result<()> {
    let config = Arc::new(Config::load()?);
    let state = AppState {
        config,
        management: Arc::new(manage::Management::load()?),
    };
    let app = Router::new()
        .route("/api/v1/system", get(system))
        .route(
            "/api/v1/update",
            get(manage::check_update).post(manage::install_update),
        )
        .route("/api/v1/update/status", get(manage::update_status))
        .route("/api/v1/versions", get(manage::installed_versions))
        .route(
            "/api/v1/versions/remove",
            axum::routing::post(manage::remove_version),
        )
        .route("/api/v1/admin/key", axum::routing::put(manage::rotate))
        .route("/api/v1/diagnostics", get(diag))
        .route("/api/v1/wifi", get(manage::wifi_status))
        .route(
            "/api/v1/wifi/module",
            axum::routing::put(manage::wifi_update),
        )
        .route("/api/v1/bluetooth", get(manage::bluetooth_status))
        .route(
            "/api/v1/bluetooth/module",
            axum::routing::put(manage::bluetooth_update),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            manage::authorize,
        ))
        .route("/", get(index))
        .route("/api/v1/health", get(health))
        .layer(DefaultBodyLimit::max(16384))
        .layer(middleware::from_fn(manage::secure_response))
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
