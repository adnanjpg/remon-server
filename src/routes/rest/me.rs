//! Endpoints scoped to the *calling device* (the one whose access token is
//! in the Authorization header), plus device management across the server,
//! which [`crate::auth::policy`] keeps to admins: list, rename, change role,
//! revoke.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;

use crate::error::{AppError, AppResult};
use crate::routes::dtos::sessions::{
    ListSessionsResponse, MeResponse, SessionInfo, UpdateSessionRequest,
};
use crate::routes::extractors::Claims;
use crate::state::AppState;
use crate::storage::repositories::DeviceRepository;

/// GET /me — the calling device and its role.
pub async fn get_me(
    claims: Claims,
    State(state): State<Arc<AppState>>,
) -> AppResult<Json<MeResponse>> {
    let device = DeviceRepository::new(state.db.clone())
        .get_by_id(&claims.device_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Device".into()))?;
    Ok(Json(MeResponse {
        device_id: device.id,
        name: device.name,
        role: device.role,
    }))
}

/// DELETE /me — the calling device unpairs itself. Its credentials and every
/// session stop working. Refused for the last admin, as revoking it is.
pub async fn delete_me(
    claims: Claims,
    State(state): State<Arc<AppState>>,
) -> AppResult<StatusCode> {
    let repo = DeviceRepository::new(state.db.clone());
    let name = repo
        .get_by_id(&claims.device_id)
        .await
        .ok()
        .flatten()
        .map(|d| d.name);
    repo.delete(&claims.device_id).await?;
    state.session_cache.clear();
    crate::services::events::record_operator(
        &state,
        &claims.device_id,
        "device_revoked",
        match &name {
            Some(n) => format!("Device '{}' unpaired itself", n),
            None => format!("Device {} unpaired itself", claims.device_id),
        },
        Some("device"),
        Some(claims.device_id.clone()),
        None,
    );
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct UpdateFcmTokenRequest {
    /// New FCM token. `null` (or `""`) clears the registration so this
    /// device stops receiving push notifications.
    pub fcm_token: Option<String>,
}

/// PATCH /me/fcm-token — update (or clear) the FCM push target for the
/// calling device. Returns 204 on success.
pub async fn update_fcm_token(
    claims: Claims,
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpdateFcmTokenRequest>,
) -> AppResult<StatusCode> {
    let repo = DeviceRepository::new(state.db.clone());
    let normalized = req.fcm_token.as_deref().filter(|s| !s.is_empty());
    repo.set_fcm_token(&claims.device_id, normalized).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// GET /me/sessions — list every device paired to this server, with the
/// caller's own device marked. Used by the settings page's session
/// management card so an admin can see (and clean up) browsers, mobile
/// apps, etc. that share access to this server.
pub async fn list_sessions(
    claims: Claims,
    State(state): State<Arc<AppState>>,
) -> AppResult<Json<ListSessionsResponse>> {
    let repo = DeviceRepository::new(state.db.clone());
    let devices = repo.get_all().await?;
    let session_counts: HashMap<String, i64> = repo
        .count_active_sessions_per_device()
        .await?
        .into_iter()
        .collect();

    let sessions: Vec<SessionInfo> = devices
        .into_iter()
        .map(|d| {
            let id = d.id.clone();
            let is_current = id == claims.device_id;
            let active = session_counts.get(&id).copied().unwrap_or(0);
            SessionInfo {
                device: d.into(),
                is_current,
                active_sessions: active,
            }
        })
        .collect();

    Ok(Json(ListSessionsResponse { sessions }))
}

/// PATCH /me/sessions/{id} — rename a paired device, change its role, or
/// both. A role change takes effect on the device's next request; demoting
/// the last admin is refused with 409. 204 on success.
pub async fn update_session(
    claims: Claims,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateSessionRequest>,
) -> AppResult<StatusCode> {
    let name = match req.name.as_deref().map(str::trim) {
        Some("") => {
            return Err(AppError::BadRequest("name must not be empty".to_string()));
        }
        other => other,
    };
    if name.is_none() && req.role.is_none() {
        return Err(AppError::BadRequest(
            "give a name, a role, or both".to_string(),
        ));
    }

    let repo = DeviceRepository::new(state.db.clone());
    // The role first: it is the change that can be refused, and a refusal
    // should leave the name alone too.
    if let Some(role) = req.role {
        let before = repo.get_by_id(&id).await?;
        repo.set_role(&id, role).await?;
        // Cached sessions carry the old role.
        state.session_cache.clear();
        if let Some(before) = before.filter(|d| d.role != role) {
            crate::services::events::record_operator(
                &state,
                &claims.device_id,
                "device_role_changed",
                format!("Device '{}' is now {}", before.name, role),
                Some("device"),
                Some(id.clone()),
                Some(serde_json::json!({ "from": before.role, "to": role })),
            );
        }
    }
    if let Some(name) = name {
        repo.update_name(&id, name).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// DELETE /me/sessions/{id} — revoke a paired device. Cascades to the
/// `sessions` table via FK so all live JWTs for that device stop
/// authenticating immediately. Calling this with the caller's own
/// `device_id` self-revokes — the next refresh will fail and the
/// browser bounces back to /unlock. Refused for the last admin.
pub async fn revoke_session(
    claims: Claims,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<StatusCode> {
    let repo = DeviceRepository::new(state.db.clone());
    // Name read before the delete — afterwards there is nothing to name
    // the audit row with.
    let revoked_name = repo.get_by_id(&id).await.ok().flatten().map(|d| d.name);
    repo.delete(&id).await?;
    // The cascade happens inside SQLite, so there is no per-jti signal to
    // evict on — drop the auth cache wholesale.
    state.session_cache.clear();
    crate::services::events::record_operator(
        &state,
        &claims.device_id,
        "device_revoked",
        match &revoked_name {
            Some(n) => format!("Device '{}' revoked", n),
            None => format!("Device {} revoked", id),
        },
        Some("device"),
        Some(id),
        None,
    );
    Ok(StatusCode::NO_CONTENT)
}
