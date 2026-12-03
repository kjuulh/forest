use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum_extra::extract::Form;
use forage_core::integrations::event_sink::secrets::{MAX_SECRET_VALUE, validate_secret_name};
use std::collections::HashMap;

use forage_core::integrations::IntegrationConfig;
use forage_core::platform::{
    ForestSecrets, PlatformError, SecretSettingsUpdate, normalise_policy_lines,
};
use forage_core::session::CachedOrg;
use serde::Deserialize;

use super::{error_page, internal_error, require_org_membership};
use crate::auth::{self, Session};
use crate::state::AppState;
use crate::views::secrets::{
    OrgSecretPage, OrgSecretsPage, SecretRow, VersionRow, secret_href, secrets_href,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/orgs/{org}/settings/secrets", get(page).post(set))
        .route("/orgs/{org}/settings/secrets/{name}", get(detail))
        .route("/orgs/{org}/settings/secrets/{name}/delete", post(delete))
        .route("/orgs/{org}/settings/secrets/{name}/settings", post(update_settings))
        .route(
            "/orgs/{org}/settings/secrets/{name}/versions/{version}/disable",
            post(disable_version),
        )
}

#[derive(Deserialize)]
struct SettingsForm {
    _csrf: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    rotate_after_days: String,
    #[serde(default)]
    policy: String,
    #[serde(default)]
    policy_seen: String,
}

#[derive(Deserialize, Default)]
struct DetailQuery {
    updated: Option<String>,
    disabled: Option<i64>,
}

/// Forest cannot see Forage's integrations, so Forage adds the event sinks
/// that send each secret to its "used by".
async fn integrations_using_secrets(state: &AppState, org: &str) -> HashMap<String, Vec<String>> {
    let Some(store) = &state.integration_store else {
        return HashMap::new();
    };
    let integrations = match store.list_integrations(org).await {
        Ok(i) => i,
        Err(e) => {
            tracing::warn!(org = %org, error = %e, "could not list integrations for secret usage");
            return HashMap::new();
        }
    };
    let mut uses: HashMap<String, Vec<String>> = HashMap::new();
    for integration in integrations {
        if let IntegrationConfig::EventSink { credential: Some(secret), .. } = &integration.config {
            uses.entry(secret.clone()).or_default().push(integration.name.clone());
        }
    }
    uses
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
    let integrations = integrations_using_secrets(state, org).await;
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
        secrets: secrets
            .iter()
            .map(|s| {
                SecretRow::from_secret(s, integrations.get(&s.name).map(Vec::as_slice).unwrap_or(&[]))
            })
            .collect(),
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

struct DetailRender {
    status: StatusCode,
    notice: Option<String>,
    error: Option<String>,
}

async fn render_detail(
    state: &AppState,
    session: &Session,
    org: &str,
    name: &str,
    cached_org: &CachedOrg,
    r: DetailRender,
) -> Result<Response, Response> {
    let client = require_client(state)?;
    let not_found = || error_page(state, StatusCode::NOT_FOUND, "Not found", "That secret does not exist.");
    let fetch_error = |e: PlatformError, what: &str| match e {
        PlatformError::NotFound(_) => not_found(),
        PlatformError::PermissionDenied(_) => error_page(
            state,
            StatusCode::FORBIDDEN,
            "Access denied",
            "You don't have access to this organisation.",
        ),
        e => internal_error(state, what, &e),
    };
    let secret = client
        .get_secret(&session.access_token, org, name)
        .await
        .map_err(|e| fetch_error(e, "get secret"))?;
    let versions = client
        .list_secret_versions(&session.access_token, org, name)
        .await
        .map_err(|e| fetch_error(e, "list secret versions"))?;
    let integrations = integrations_using_secrets(state, org).await;

    let page = OrgSecretPage {
        chrome: crate::views::org_settings::chrome(
            state,
            session,
            org,
            format!("{name} - Secrets - {org} - Forest"),
            "Organisation secret".into(),
        ),
        org: org.to_string(),
        csrf_token: session.csrf_token.clone(),
        rotate_after_days: secret.rotate_after_days.map(|d| d.to_string()).unwrap_or_default(),
        policy_text: secret.use_policy.join("\n"),
        secret: SecretRow::from_secret(
            &secret,
            integrations.get(&secret.name).map(Vec::as_slice).unwrap_or(&[]),
        ),
        versions: versions.iter().map(VersionRow::from_version).collect(),
        can_manage: is_admin(cached_org),
        notice: r.notice,
        error: r.error,
    };
    Ok((r.status, Html(crate::views::pages::org_secret::render(&page))).into_response())
}

async fn detail(
    State(state): State<AppState>,
    session: Session,
    Path((org, name)): Path<(String, String)>,
    Query(query): Query<DetailQuery>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    if !validate_secret_name(&name) {
        return Err(error_page(&state, StatusCode::NOT_FOUND, "Not found", "That secret does not exist."));
    }
    let notice = match (query.updated, query.disabled) {
        (_, Some(v)) => Some(format!("Version {v} disabled.")),
        (Some(_), None) => Some("Settings saved.".to_string()),
        _ => None,
    };
    render_detail(
        &state,
        &session,
        &org,
        &name,
        cached_org,
        DetailRender { status: StatusCode::OK, notice, error: None },
    )
    .await
}

async fn update_settings(
    State(state): State<AppState>,
    session: Session,
    Path((org, name)): Path<(String, String)>,
    Form(form): Form<SettingsForm>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    require_admin(&state, cached_org)?;
    validate_csrf(&state, &session, &form._csrf)?;
    let client = require_client(&state)?;
    if !validate_secret_name(&name) {
        return Err(error_page(&state, StatusCode::BAD_REQUEST, "Invalid request", "Invalid secret name."));
    }

    let failed = |status, error: String| DetailRender { status, notice: None, error: Some(error) };
    let rotate_after_days = match form.rotate_after_days.trim() {
        "" => 0,
        days => match days.parse::<u32>() {
            Ok(d) => d,
            Err(_) => {
                return render_detail(
                    &state,
                    &session,
                    &org,
                    &name,
                    cached_org,
                    failed(StatusCode::UNPROCESSABLE_ENTITY, "The rotation interval is a whole number of days.".into()),
                )
                .await;
            }
        },
    };
    let policy = normalise_policy_lines(&form.policy);
    let seen = normalise_policy_lines(&form.policy_seen);
    let policy_changed = policy != seen;
    let settings = SecretSettingsUpdate {
        description: Some(form.description.trim().to_string()),
        rotate_after_days: Some(rotate_after_days),
        use_policy: policy_changed.then_some(policy),
        expected_use_policy: policy_changed.then_some(seen),
    };

    match client.update_secret(&session.access_token, &org, &name, settings).await {
        Ok(_) => {
            tracing::info!(org = %org, secret = %name, by = %session.user.user_id, "organisation secret settings changed");
            Ok(Redirect::to(&format!("{}?updated=1", secret_href(&org, &name))).into_response())
        }
        Err(e) => match refusal(&e) {
            Some((status, message)) => {
                render_detail(&state, &session, &org, &name, cached_org, failed(status, message)).await
            }
            None => Err(internal_error(&state, "update secret", &e)),
        },
    }
}

async fn disable_version(
    State(state): State<AppState>,
    session: Session,
    Path((org, name, version)): Path<(String, String, i64)>,
    Form(form): Form<CsrfForm>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    require_admin(&state, cached_org)?;
    validate_csrf(&state, &session, &form._csrf)?;
    let client = require_client(&state)?;
    if !validate_secret_name(&name) {
        return Err(error_page(&state, StatusCode::BAD_REQUEST, "Invalid request", "Invalid secret name."));
    }

    match client.disable_secret_version(&session.access_token, &org, &name, version).await {
        Ok(()) => {
            tracing::warn!(org = %org, secret = %name, version, by = %session.user.user_id, "organisation secret version disabled");
            Ok(Redirect::to(&format!("{}?disabled={version}", secret_href(&org, &name))).into_response())
        }
        Err(e) => match refusal(&e) {
            Some((status, message)) => {
                render_detail(
                    &state,
                    &session,
                    &org,
                    &name,
                    cached_org,
                    DetailRender { status, notice: None, error: Some(message) },
                )
                .await
            }
            None => Err(internal_error(&state, "disable secret version", &e)),
        },
    }
}
