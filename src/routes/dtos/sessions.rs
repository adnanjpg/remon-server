//! Device DTOs: the calling device's own view (`/me`), and the admin's
//! view of every browser and app paired to this server, which backs the
//! session card on the web client's settings page.

use serde::{Deserialize, Serialize};

use crate::auth::policy::Role;
use crate::models::auth::Device;

/// `GET /me`: who the caller is and what it may do, so a client can hide
/// what its role cannot reach.
#[derive(Debug, Serialize)]
pub struct MeResponse {
    pub device_id: String,
    pub name: String,
    pub role: Role,
}

/// One paired device, augmented with two pieces of context the client
/// needs to render the row meaningfully:
/// - `is_current`: was this token issued to the device making the
///   request? Lets the UI tag "this device" and warn before self-revoke.
/// - `active_sessions`: how many non-expired JWT sessions reference
///   this device. Zero means paired but logged out.
#[derive(Debug, Serialize)]
pub struct SessionInfo {
    #[serde(flatten)]
    pub device: Device,
    pub is_current: bool,
    pub active_sessions: i64,
}

#[derive(Debug, Serialize)]
pub struct ListSessionsResponse {
    pub sessions: Vec<SessionInfo>,
}

/// `PATCH /me/sessions/{id}`: rename a device, change its role, or both.
#[derive(Debug, Deserialize)]
pub struct UpdateSessionRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub role: Option<Role>,
}
