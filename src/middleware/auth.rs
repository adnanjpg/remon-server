//! Authentication middleware

use axum::{
    extract::{MatchedPath, Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use log::warn;
use std::sync::Arc;

use crate::auth::policy;
use crate::auth::service::AuthService;
use crate::error::AppError;
use crate::routes::extractors::Claims;
use crate::state::AppState;
use crate::storage::repositories::DeviceRepository;

/// Validates the JWT access token, checks that its jti is still in the
/// `sessions` table (not revoked via logout or refresh-rotation), checks the
/// device's role against the route's rule in [`policy::RULES`], and injects
/// `Claims` into request extensions.
///
/// Applied with `Router::layer`, so it runs after routing and sees the
/// route's registered pattern. A route without a rule is refused to every
/// role.
///
/// Only `Authorization: Bearer <jwt>` is read here. A token in the URL
/// ends up in proxy access logs, so it is accepted on WebSocket routes alone;
/// see [`auth_middleware_with_query`].
pub async fn auth_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    authenticate(&state, req, next, false).await
}

/// [`auth_middleware`] that also takes `?access_token=<jwt>`, for
/// `new WebSocket(...)`, which cannot send headers. The trace layer in
/// `main.rs` redacts it from logged URIs.
pub async fn auth_middleware_with_query(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    authenticate(&state, req, next, true).await
}

async fn authenticate(
    state: &AppState,
    mut req: Request,
    next: Next,
    allow_query: bool,
) -> Result<Response, AppError> {
    let token = extract_token(&req, allow_query).ok_or(AppError::Unauthorized)?;

    let auth_service = AuthService::new(state.auth_config.clone());
    let claims = auth_service
        .validate_access_token(&token)
        .map_err(|_| AppError::InvalidToken)?;

    // Revocation check: positive in-memory cache first, DB on a miss. Only
    // DB-confirmed jtis ever enter the cache; logout/rotation/revoke and role
    // changes evict (see SessionCache for the staleness bound when they don't).
    let role = match state.session_cache.check(&claims.jti) {
        Some(role) => role,
        None => {
            let role = DeviceRepository::new(state.db.clone())
                .session_role(&claims.jti)
                .await?
                .ok_or(AppError::InvalidToken)?;
            state.session_cache.insert(&claims.jti, role);
            role
        }
    };

    // Every route the router matched carries its pattern; without one there
    // is no route, and the router's own answer would be the same 404.
    let Some(pattern) = req.extensions().get::<MatchedPath>().cloned() else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    match policy::required(req.method().as_str(), pattern.as_str()) {
        Some(least) if role >= least => {}
        Some(least) => return Err(AppError::RoleRequired(least)),
        None => {
            warn!(
                "{} {} has no access rule in auth::policy; refused",
                req.method(),
                pattern.as_str()
            );
            return Err(AppError::Forbidden(
                "This route has no access rule".to_string(),
            ));
        }
    }

    req.extensions_mut().insert(Claims {
        device_id: claims.sub,
        jti: claims.jti,
        role,
    });

    Ok(next.run(req).await)
}

fn extract_token(req: &Request, allow_query: bool) -> Option<String> {
    if let Some(token) = req
        .headers()
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(parse_bearer)
    {
        return Some(token.to_string());
    }

    if !allow_query {
        return None;
    }
    req.uri().query().and_then(|q| {
        q.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == "access_token").then(|| v.to_string())
        })
    })
}

/// RFC 7235 auth schemes are case-insensitive (`Bearer` / `bearer` / `BEARER`
/// are all valid). The strict `strip_prefix("Bearer ")` we had before locked
/// out callers that happened to lowercase the scheme.
fn parse_bearer(header: &str) -> Option<&str> {
    let (scheme, rest) = header.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("Bearer")
        .then_some(rest.trim_start())
}
