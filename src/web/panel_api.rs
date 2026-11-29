//! Pages and widgets of modules: rendering and their buttons and forms.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use super::api::api_error;
use super::AppState;

macro_rules! loader {
    ($state:expr) => {
        match $state.loader.as_ref() {
            Some(loader) => loader,
            None => {
                return api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "modules are not loaded yet",
                )
            }
        }
    };
}

pub async fn page(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let loader = loader!(state);
    match loader.panel_render(&name, false).await {
        Ok(components) => Json(json!({ "components": components })).into_response(),
        Err(error) => api_error(StatusCode::BAD_REQUEST, format!("{error:#}")),
    }
}

#[derive(Deserialize)]
pub struct ActionRequest {
    action: String,
    #[serde(default)]
    values: Value,
}

pub async fn action(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(body): Json<ActionRequest>,
) -> Response {
    let loader = loader!(state);
    if body.action.is_empty() || body.action.len() > 64 {
        return api_error(StatusCode::BAD_REQUEST, "invalid action");
    }
    match loader.panel_action(&name, &body.action, body.values).await {
        Ok(result) => Json(result).into_response(),
        Err(error) => api_error(StatusCode::BAD_REQUEST, format!("{error:#}")),
    }
}

/// Every Overview widget, rendered. A widget that fails shows its error instead.
pub async fn widgets(State(state): State<AppState>) -> Response {
    let loader = loader!(state);
    let mut out = Vec::new();
    for (module, title) in loader.panel_widgets().await {
        let components = match loader.panel_render(&module, true).await {
            Ok(components) => components,
            Err(error) => {
                json!([{ "type": "alert", "kind": "error", "text": format!("{error:#}") }])
            }
        };
        out.push(json!({ "module": module, "title": title, "components": components }));
    }
    Json(out).into_response()
}
