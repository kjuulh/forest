use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum_extra::extract::Form;
use forage_core::integrations::event_sink::secrets::{MAX_SECRET_VALUE, validate_secret_name};
use forage_core::platform::{ForestSecrets, PlatformError};
use forage_core::session::CachedOrg;
use serde::Deserialize;

use super::{error_page, internal_error, require_org_membership};
use crate::auth::{self, Session};
use crate::state::AppState;
use crate::views::secrets::{OrgSecretsPage, SecretRow, secrets_href};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/orgs/{org}/settings/secrets", get(page).post(set))
        .route("/orgs/{org}/settings/secrets/{name}/delete", post(delete))
}

/// Holds a submitted value, so it deliberately has no `Debug`.
#[derive(Deserialize)]
struct SetForm {
    _csrf: String,
    name: String,
    value: zeroize::Zeroizing<String>,
}

#[derive(Deserialize)]
struct CsrfForm {
    _csrf: String,
}

#[derive(Deserialize, Default)]
struct PageQuery {
    saved: Option<String>,
    deleted: Option<String>,
}

fn is_admin(org: &CachedOrg) -> bool {
    org.role == "owner" || org.role == "admin"
}

fn require_admin(state: &AppState, org: &CachedOrg) -> Result<(), Response> {
    if is_admin(org) {
        Ok(())
    } else {
        Err(error_page(
            state,
            StatusCode::FORBIDDEN,
            "Access denied",
            "Only an organisation admin can change secrets.",
        ))
    }
}

fn require_client(state: &AppState) -> Result<Arc<dyn ForestSecrets>, Response> {
    state.secrets_client.clone().ok_or_else(|| {
        error_page(
            state,
            StatusCode::SERVICE_UNAVAILABLE,
            "Not available",
            "Secrets are not available on this Forest.",
        )
    })
}

fn validate_csrf(state: &AppState, session: &Session, token: &str) -> Result<(), Response> {
    if auth::validate_csrf(session, token) {
        Ok(())
    } else {
        Err(error_page(
            state,
            StatusCode::FORBIDDEN,
            "Invalid request",
            "CSRF validation failed. Please try again.",
        ))
    }
}

fn refusal(error: &PlatformError) -> Option<(StatusCode, String)> {
    match error {
        PlatformError::PermissionDenied(_) => Some((
            StatusCode::FORBIDDEN,
            "Forest refused: only an organisation admin can change secrets.".into(),
        )),
        PlatformError::InvalidArgument(m) => Some((StatusCode::BAD_REQUEST, m.clone())),
        PlatformError::NotFound(_) => {
            Some((StatusCode::NOT_FOUND, "That secret does not exist.".into()))
        }
        _ => None,
    }
}

struct Render {
    status: StatusCode,
    error: Option<String>,
    new_name: String,
    query: PageQuery,
}

async fn render(
    state: &AppState,
    session: &Session,
    org: &str,
    cached_org: &CachedOrg,
    r: Render,
) -> Result<Response, Response> {
    let client = require_client(state)?;
    let secrets = client
        .list_secrets(&session.access_token, org)
        .await
        .map_err(|e| match e {
            PlatformError::PermissionDenied(_) => error_page(
                state,
                StatusCode::FORBIDDEN,
                "Access denied",
                "You don't have access to this organisation.",
            ),
            e => internal_error(state, "list secrets", &e),
        })?;
    let page = OrgSecretsPage {
        chrome: crate::views::org_settings::chrome(
            state,
            session,
            org,
            format!("Secrets - {org} - Forest"),
            "Organisation secrets".into(),
        ),
        org: org.to_string(),
        csrf_token: session.csrf_token.clone(),
        secrets: secrets.iter().map(SecretRow::from_secret).collect(),
        can_manage: is_admin(cached_org),
        saved: r.query.saved.filter(|n| validate_secret_name(n)),
        deleted: r.query.deleted.filter(|n| validate_secret_name(n)),
        error: r.error,
        new_name: r.new_name,
    };
    Ok((r.status, Html(crate::views::pages::org_secrets::render(&page))).into_response())
}

async fn page(
    State(state): State<AppState>,
    session: Session,
    Path(org): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    render(
        &state,
        &session,
        &org,
        cached_org,
        Render {
            status: StatusCode::OK,
            error: None,
            new_name: String::new(),
            query,
        },
    )
    .await
}

async fn set(
    State(state): State<AppState>,
    session: Session,
    Path(org): Path<String>,
    Form(form): Form<SetForm>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    require_admin(&state, cached_org)?;
    validate_csrf(&state, &session, &form._csrf)?;
    let client = require_client(&state)?;

    let invalid = if !validate_secret_name(&form.name) {
        Some("A secret name is 1-128 characters of letters, digits, '-', '_' and '.'.".to_string())
    } else if form.value.is_empty() {
        Some("A secret needs a value.".to_string())
    } else if form.value.len() > MAX_SECRET_VALUE {
        Some(format!("A secret value is at most {} KiB.", MAX_SECRET_VALUE / 1024))
    } else {
        None
    };
    let failed = |status, error: String, name: String| Render {
        status,
        error: Some(error),
        new_name: name,
        query: PageQuery::default(),
    };
    if let Some(error) = invalid {
        let name = if validate_secret_name(&form.name) { form.name.clone() } else { String::new() };
        return render(&state, &session, &org, cached_org, failed(StatusCode::UNPROCESSABLE_ENTITY, error, name)).await;
    }

    match client
        .set_secret(&session.access_token, &org, &form.name, &form.value)
        .await
    {
        Ok(saved) => {
            tracing::info!(org = %org, secret = %saved.name, version = saved.version, by = %session.user.user_id, "organisation secret set");
            Ok(Redirect::to(&format!(
                "{}?saved={}",
                secrets_href(&org),
                urlencoding::encode(&saved.name)
            ))
            .into_response())
        }
        Err(e) => match refusal(&e) {
            Some((status, message)) => {
                render(&state, &session, &org, cached_org, failed(status, message, form.name.clone())).await
            }
            None => Err(internal_error(&state, "set secret", &e)),
        },
    }
}

async fn delete(
    State(state): State<AppState>,
    session: Session,
    Path((org, name)): Path<(String, String)>,
    Form(form): Form<CsrfForm>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    require_admin(&state, cached_org)?;
    validate_csrf(&state, &session, &form._csrf)?;
    let client = require_client(&state)?;
    if !validate_secret_name(&name) {
        return Err(error_page(&state, StatusCode::BAD_REQUEST, "Invalid request", "Invalid secret name."));
    }

    match client.delete_secret(&session.access_token, &org, &name).await {
        Ok(()) => {
            tracing::info!(org = %org, secret = %name, by = %session.user.user_id, "organisation secret deleted");
            Ok(Redirect::to(&format!(
                "{}?deleted={}",
                secrets_href(&org),
                urlencoding::encode(&name)
            ))
            .into_response())
        }
        Err(e) => match refusal(&e) {
            Some((status, message)) => {
                render(
                    &state,
                    &session,
                    &org,
                    cached_org,
                    Render { status, error: Some(message), new_name: String::new(), query: PageQuery::default() },
                )
                .await
            }
            None => Err(internal_error(&state, "delete secret", &e)),
        },
    }
}
