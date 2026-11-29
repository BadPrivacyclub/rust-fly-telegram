//! The Anti-stalk tab: settings, scans, reports, one person, and actions.

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use super::api::{api_error, api_ok};
use super::AppState;
use crate::antistalk::{self, report, Settings};

/// Suspects the overview sends at most.
const SUSPECT_LIMIT: usize = 500;

pub async fn overview(State(state): State<AppState>) -> Response {
    let services = &state.services;
    let settings = antistalk::settings(state.db()).await;
    let index = match services.antistalk.index(state.db()).await {
        Ok(index) => index,
        Err(error) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")),
    };
    let suspects = report::suspects(&index, &settings);
    let follows = report::follows(&index, &settings);
    let links = report::links(&index, &settings);
    let groups = report::groups(&index, &settings, &suspects);
    let connected = services
        .accounts
        .list()
        .await
        .into_iter()
        .map(|h| json!({ "session": h.session_file, "name": h.name, "user_id": h.user_id }))
        .collect::<Vec<_>>();
    let count = |status: antistalk::index::GroupStatus| {
        groups.iter().filter(|g| g.status == status).count()
    };
    let job = services.antistalk.job_id();
    let job = match job {
        Some(id) => services.jobs.get(&id).await,
        None => None,
    };
    Json(json!({
        "settings": settings,
        "accounts": connected,
        "scanned": index.accounts,
        "scanned_at": index.scanned_at,
        "running": services.antistalk.running(),
        "job": job,
        "stats": {
            "groups": groups.len(),
            "read": count(antistalk::index::GroupStatus::Ok),
            "hidden": count(antistalk::index::GroupStatus::Hidden),
            "too_large": count(antistalk::index::GroupStatus::TooLarge),
            "errors": count(antistalk::index::GroupStatus::Error),
            "people": index.users.len(),
            "listed": suspects.len(),
            "flagged": suspects.iter().filter(|s| s.score >= settings.threshold).count(),
            "follows": follows.len(),
            "bridges": links.bridges.len(),
        },
        "suspects": suspects.into_iter().take(SUSPECT_LIMIT).collect::<Vec<_>>(),
        "follows": follows,
        "links": links,
        "groups": groups,
    }))
    .into_response()
}

pub async fn save_settings(State(state): State<AppState>, Json(body): Json<Settings>) -> Response {
    match antistalk::save_settings(state.db(), body).await {
        Ok(settings) => Json(json!({ "ok": true, "settings": settings })).into_response(),
        Err(error) => api_error(StatusCode::BAD_REQUEST, format!("{error:#}")),
    }
}

pub async fn scan(State(state): State<AppState>) -> Response {
    match antistalk::start_scan(&state.services).await {
        Ok(job) => Json(json!({ "ok": true, "job": job })).into_response(),
        Err(error) => api_error(StatusCode::CONFLICT, format!("{error:#}")),
    }
}

pub async fn person(State(state): State<AppState>, Path(id): Path<i64>) -> Response {
    let settings = antistalk::settings(state.db()).await;
    let index = match state.services.antistalk.index(state.db()).await {
        Ok(index) => index,
        Err(error) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")),
    };
    match antistalk::person_detail(&index, &settings, id) {
        Some(detail) => Json(detail).into_response(),
        None => api_error(StatusCode::NOT_FOUND, "this person is not in the index"),
    }
}

#[derive(Deserialize)]
pub struct ActionRequest {
    action: String,
    id: i64,
}

pub async fn action(State(state): State<AppState>, Json(body): Json<ActionRequest>) -> Response {
    let services = &state.services;
    let db = state.db();
    let result = match body.action.as_str() {
        "whitelist" | "unwhitelist" => {
            antistalk::set_list(db, "whitelist", body.id, body.action == "whitelist")
                .await
                .map(|_| json!({ "ok": true }))
        }
        "watch" | "unwatch" => {
            antistalk::set_list(db, "watchlist", body.id, body.action == "watch")
                .await
                .map(|_| json!({ "ok": true }))
        }
        "exclude" | "include" => {
            antistalk::set_list(db, "excluded_groups", body.id, body.action == "exclude")
                .await
                .map(|_| json!({ "ok": true }))
        }
        "block" => antistalk::block(services, body.id)
            .await
            .map(|count| json!({ "ok": true, "count": count })),
        "ban" => antistalk::ban(services, body.id)
            .await
            .map(|count| json!({ "ok": true, "count": count })),
        _ => return api_error(StatusCode::BAD_REQUEST, "unknown action"),
    };
    match result {
        Ok(body) => Json(body).into_response(),
        Err(error) => api_error(StatusCode::BAD_REQUEST, format!("{error:#}")),
    }
}

pub async fn clear(State(state): State<AppState>) -> Response {
    if state.services.antistalk.running() {
        return api_error(StatusCode::CONFLICT, "a scan is running");
    }
    match state.services.antistalk.clear().await {
        Ok(()) => api_ok(),
        Err(error) => api_error(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")),
    }
}

#[derive(Deserialize)]
pub struct ExportQuery {
    #[serde(default)]
    min_score: u8,
}

pub async fn export(State(state): State<AppState>, Query(query): Query<ExportQuery>) -> Response {
    let settings = antistalk::settings(state.db()).await;
    let index = match state.services.antistalk.index(state.db()).await {
        Ok(index) => index,
        Err(error) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")),
    };
    let suspects = report::suspects(&index, &settings)
        .into_iter()
        .filter(|s| s.score >= query.min_score)
        .collect::<Vec<_>>();
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"antistalk.csv\"".to_string(),
            ),
        ],
        antistalk::suspects_csv(&suspects),
    )
        .into_response()
}
