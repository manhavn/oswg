use super::AppState;
use axum::{
    Json,
    extract::{Request, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{env, path::PathBuf, time::Duration};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::Mutex,
    time::timeout,
};

pub(super) struct Management {
    token: Option<PathBuf>,
    // Never queue stale writes or start a second privileged transaction.
    transaction: Mutex<()>,
}

impl Management {
    pub fn load() -> anyhow::Result<Self> {
        let token = env::var_os("OSWG_ADMIN_TOKEN").map(PathBuf::from);
        Ok(Self {
            token,
            transaction: Mutex::new(()),
        })
    }
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

fn authorized(headers: &HeaderMap, token: &str) -> bool {
    if let Some(site) = headers.get("sec-fetch-site")
        && site != "same-origin"
        && site != "none"
    {
        return false;
    }
    headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.as_bytes().strip_prefix(b"Bearer "))
        .is_some_and(|key| bool::from(key.ct_eq(token.as_bytes())))
}

pub(super) async fn authorize(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let Some(path) = &state.management.token else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Chưa thiết lập khóa quản trị cho dịch vụ OSWG.",
        );
    };
    let Ok(raw) = tokio::fs::read_to_string(path).await else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Không đọc được khóa quản trị.",
        );
    };
    let token = raw.trim_end_matches(['\r', '\n']);
    if !(8..=64).contains(&token.len())
        || !token.bytes().all(|b| b.is_ascii_graphic())
        || !authorized(req.headers(), token)
    {
        return error(StatusCode::UNAUTHORIZED, "Khóa quản trị không hợp lệ.");
    }
    next.run(req).await
}

pub(super) async fn secure_response(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(
        "default-src 'none'; connect-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
    ));
    response
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    id: String,
    enabled: bool,
    ssid: String,
    password: Option<String>,
    channel: u16,
    secondary_channel: Option<u16>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BluetoothChange {
    id: String,
    enabled: bool,
    name: String,
    discoverable: bool,
    pairable: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rotation {
    current: String,
    new_key: String,
}

pub(super) async fn rotate(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<Rotation>, JsonRejection>,
) -> Response {
    let Ok(Json(change)) = body else {
        return error(StatusCode::BAD_REQUEST, "Yêu cầu đổi khóa không hợp lệ.");
    };
    if !authorized(&headers, &change.current) {
        return error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Khóa hiện tại không đúng.",
        );
    }
    invoke(
        &state.management,
        json!({"action":"rotate","current":change.current,"new_key":change.new_key}),
    )
    .await
}

pub(super) async fn wifi_status(State(state): State<AppState>) -> Response {
    invoke(&state.management, json!({"action":"status"})).await
}

pub(super) async fn wifi_update(
    State(state): State<AppState>,
    body: Result<Json<Change>, JsonRejection>,
) -> Response {
    let Ok(Json(change)) = body else {
        return error(
            StatusCode::BAD_REQUEST,
            "Dữ liệu cấu hình Wi-Fi không hợp lệ.",
        );
    };
    let mut request = json!({
        "action":"apply", "id":change.id, "enabled":change.enabled,
        "ssid":change.ssid, "channel":change.channel, "secondary_channel":change.secondary_channel
    });
    if let Some(password) = change.password.filter(|p| !p.is_empty()) {
        request["password"] = Value::String(password);
    }
    invoke(&state.management, request).await
}

pub(super) async fn bluetooth_status() -> Response {
    bluetooth(json!({"action":"status"})).await
}

pub(super) async fn bluetooth_update(
    body: Result<Json<BluetoothChange>, JsonRejection>,
) -> Response {
    let Ok(Json(change)) = body else {
        return error(
            StatusCode::BAD_REQUEST,
            "Dữ liệu cấu hình Bluetooth không hợp lệ.",
        );
    };
    bluetooth(json!({
        "action":"apply", "id":change.id, "enabled":change.enabled,
        "name":change.name, "discoverable":change.discoverable, "pairable":change.pairable
    }))
    .await
}

async fn bluetooth(request: Value) -> Response {
    match timeout(
        Duration::from_secs(30),
        exchange("/run/oswg-bt.sock", request),
    )
    .await
    {
        Ok(Ok(data)) if data.get("error").is_some() => {
            (StatusCode::UNPROCESSABLE_ENTITY, Json(data)).into_response()
        }
        Ok(Ok(data)) => Json(data).into_response(),
        _ => error(
            StatusCode::BAD_GATEWAY,
            "Không kết nối được dịch vụ quản lý Bluetooth.",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Release {
    version: String,
}

pub(super) async fn check_update() -> Response {
    updater(json!({"action":"check"})).await
}

pub(super) async fn update_status() -> Response {
    updater(json!({"action":"status"})).await
}

pub(super) async fn install_update(Json(release): Json<Release>) -> Response {
    updater(json!({"action":"install", "version":release.version})).await
}
pub(super) async fn installed_versions() -> Response {
    updater(json!({"action":"versions"})).await
}

pub(super) async fn remove_version(body: Result<Json<Release>, JsonRejection>) -> Response {
    let Ok(Json(release)) = body else {
        return error(
            StatusCode::BAD_REQUEST,
            "Yêu cầu gỡ phiên bản không hợp lệ.",
        );
    };
    updater(json!({"action":"remove", "version":release.version})).await
}

async fn updater(request: Value) -> Response {
    match timeout(
        Duration::from_secs(30),
        exchange("/run/oswg-update.sock", request),
    )
    .await
    {
        Ok(Ok(data)) if data.get("error").is_some() => {
            (StatusCode::UNPROCESSABLE_ENTITY, Json(data)).into_response()
        }
        Ok(Ok(data)) => Json(data).into_response(),
        _ => error(
            StatusCode::BAD_GATEWAY,
            "Không kết nối được dịch vụ cập nhật OSWG.",
        ),
    }
}

async fn exchange(path: &str, request: Value) -> anyhow::Result<Value> {
    let mut socket = UnixStream::connect(path).await?;
    socket.write_all(&serde_json::to_vec(&request)?).await?;
    socket.shutdown().await?;
    let mut response = Vec::new();
    socket.take(512 * 1024).read_to_end(&mut response).await?;
    Ok(serde_json::from_slice(&response)?)
}

async fn invoke(management: &Management, request: Value) -> Response {
    let Ok(_guard) = management.transaction.try_lock() else {
        return error(
            StatusCode::CONFLICT,
            "Hệ thống đang xử lý yêu cầu khác. Vui lòng thử lại.",
        );
    };
    match timeout(
        Duration::from_secs(60),
        exchange("/run/oswg-manage.sock", request),
    )
    .await
    {
        Ok(Ok(data)) if data.get("error").is_some() => {
            (StatusCode::UNPROCESSABLE_ENTITY, Json(data)).into_response()
        }
        Ok(Ok(data)) => Json(data).into_response(),
        Ok(Err(err)) => {
            tracing::error!("Wi-Fi helper communication: {err}");
            error(
                StatusCode::BAD_GATEWAY,
                "Không thể liên lạc với dịch vụ quản lý Wi-Fi.",
            )
        }
        Err(_) => error(
            StatusCode::GATEWAY_TIMEOUT,
            "Quá thời gian chờ. Hãy tải lại để kiểm tra trạng thái Wi-Fi.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn management_requires_exact_bearer_and_same_origin() {
        let mut headers = HeaderMap::new();
        assert!(!authorized(&headers, "admin"));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer admin"),
        );
        assert!(!authorized(&headers, "admin1"));
        assert!(!authorized(&headers, "other"));
        assert!(authorized(&headers, "admin"));
        headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!authorized(&headers, "admin"));
    }

    #[test]
    fn rejects_privileged_command_injection() {
        let payload = json!({"ssid":"LAN", "channel":1, "action":"exec", "interface":"eth0"});
        assert!(serde_json::from_value::<Change>(payload).is_err());
    }
}
