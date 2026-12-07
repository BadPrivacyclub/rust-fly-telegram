//! Session guard in the panel: settings, a check now, and the incidents it recorded.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use super::api::{api_error, api_ok};
use super::AppState;
use crate::session_guard::{self, Settings};

pub async fn overview(State(state): State<AppState>) -> Response {
    let db = state.db();
    Json(json!({
        "settings": session_guard::settings(db).await,
        "incidents": session_guard::incidents(db).await,
        "checked_at": state.services.session_guard.checked_at(),
    }))
    .into_response()
}

pub async fn save(State(state): State<AppState>, Json(body): Json<Settings>) -> Response {
    match session_guard::save_settings(state.db(), body).await {
        Ok(settings) => Json(json!({ "ok": true, "settings": settings })).into_response(),
        Err(error) => api_error(StatusCode::BAD_REQUEST, format!("{error:#}")),
    }
}

pub async fn check(State(state): State<AppState>) -> Response {
    Json(json!({ "ok": true, "results": session_guard::check_all(&state.services).await }))
        .into_response()
}

#[derive(Deserialize)]
pub struct KillRequest {
    user_id: i64,
    /// Text, since a session hash does not fit a JavaScript number.
    hash: String,
}

pub async fn kill(State(state): State<AppState>, Json(body): Json<KillRequest>) -> Response {
    let Ok(hash) = body.hash.parse::<i64>() else {
        return api_error(StatusCode::BAD_REQUEST, "invalid session");
    };
    match session_guard::kill(&state.services, body.user_id, hash).await {
        Ok(_) => api_ok(),
        Err(error) => api_error(StatusCode::BAD_REQUEST, format!("{error:#}")),
    }
}

pub async fn clear(State(state): State<AppState>) -> Response {
    match session_guard::clear_incidents(state.db()).await {
        Ok(()) => api_ok(),
        Err(error) => api_error(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")),
    }
}
