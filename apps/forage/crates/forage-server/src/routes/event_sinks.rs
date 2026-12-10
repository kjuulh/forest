use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use std::sync::Arc;

use forage_core::integrations::IntegrationError;
use forage_core::integrations::event_sink::definitions::{
    EventSink, EventSinkInput, ForestEventSinks,
};
use forage_core::integrations::event_sink::{
    EventFilters, IntegrationEventRecord, fixture_event, mapping,
};
use forage_core::platform::PlatformError;
use serde::Deserialize;

use super::integrations::{require_admin, require_org_membership, validate_csrf};
use super::{error_page, internal_error};
use crate::auth::Session;
use crate::state::AppState;
use crate::views::event_sinks::{
    DeliveryView, EventOption, EventSinkDetailPage, EventSinkForm, InstallEventSinkPage,
    PreviewOutcome, PreviewView, SinkOption,
};
use crate::views::org_settings::{chrome as org_chrome, integration_href, integrations_href};
use crate::views::secrets::secrets_href;

const RECENT_EVENTS: i32 = 20;
const DELIVERY_ROWS: usize = 50;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/orgs/{org}/settings/integrations/install/event-sink",
            get(install_page),
        )
        .route("/orgs/{org}/settings/integrations/event-sink", post(create))
        .route(
            "/orgs/{org}/settings/integrations/{id}/event-sink",
            post(update),
        )
        .route(
            "/orgs/{org}/settings/integrations/{id}/preview",
            post(preview),
        )
        .route(
            "/orgs/{org}/settings/integrations/{id}/send-test",
            post(send_test),
        )
        .route(
            "/orgs/{org}/settings/integrations/{id}/deliveries/{delivery}/resend",
            post(resend),
        )
        .route(
            "/orgs/{org}/settings/integrations/{id}/event-sink/toggle",
            post(toggle),
        )
        .route(
            "/orgs/{org}/settings/integrations/{id}/event-sink/delete",
            post(delete),
        )
}

#[derive(Deserialize)]
struct SinkForm {
    _csrf: String,
    name: String,
    sink: String,
    #[serde(default)]
    credential: String,
    #[serde(default)]
    mapping: String,
    #[serde(default)]
    projects: String,
    #[serde(default)]
    environments: String,
    #[serde(default)]
    event_types: String,
    #[serde(default)]
    event_id: String,
    #[serde(default)]
    revision: Option<i64>,
}

impl SinkForm {
    fn view(&self) -> EventSinkForm {
        EventSinkForm {
            name: self.name.clone(),
            credential: self.credential.clone(),
            mapping: self.mapping.clone(),
            projects: self.projects.clone(),
            environments: self.environments.clone(),
            event_types: self.event_types.clone(),
        }
    }

    fn filters(&self) -> EventFilters {
        EventFilters::from_text(&self.projects, &self.environments, &self.event_types)
    }

    fn input(&self, enabled: bool) -> EventSinkInput {
        EventSinkInput {
            sink: self.sink.clone(),
            credential: Some(self.credential.trim().to_string()).filter(|c| !c.is_empty()),
            filters: self.filters(),
            mapping: self.mapping.clone(),
            enabled,
        }
    }
}

#[derive(Deserialize)]
struct EventForm {
    _csrf: String,
    #[serde(default)]
    event_id: String,
}

#[derive(Deserialize)]
struct CsrfForm {
    _csrf: String,
}

#[derive(Deserialize)]
struct ToggleForm {
    _csrf: String,
    enabled: String,
}

#[derive(Deserialize, Default)]
pub(super) struct DetailQuery {
    #[serde(default)]
    pub(super) saved: Option<String>,
    #[serde(default)]
    pub(super) test: Option<String>,
    #[serde(default)]
    pub(super) error: Option<String>,
}

fn sink_options(state: &AppState, org: &str, selected: &str) -> Vec<SinkOption> {
    state
        .sink_kinds
        .for_org(org)
        .into_iter()
        .map(|s| SinkOption {
            name: s.name.clone(),
            label: format!("{} ({})", s.name, s.kind.label()),
            selected: s.name == selected,
        })
        .collect()
}

pub(super) fn sinks_client(state: &AppState) -> Result<Arc<dyn ForestEventSinks>, Response> {
    state.event_sinks.clone().ok_or_else(|| {
        error_page(
            state,
            StatusCode::SERVICE_UNAVAILABLE,
            "Not available",
            "Event sinks are managed in Forest, which this Forage is not connected to.",
        )
    })
}

fn platform_error(state: &AppState, what: &str, e: PlatformError) -> Response {
    match e {
        PlatformError::PermissionDenied(_) | PlatformError::NotAuthenticated => error_page(
            state,
            StatusCode::FORBIDDEN,
            "Access denied",
            "You must be an admin to manage integrations.",
        ),
        PlatformError::NotFound(_) => error_page(
            state,
            StatusCode::NOT_FOUND,
            "Not found",
            "Integration not found.",
        ),
        e => internal_error(state, what, &e),
    }
}

fn require_sinks(state: &AppState, org: &str) -> Result<(), Response> {
    if state.event_deliveries.is_some() && !state.sink_kinds.for_org(org).is_empty() {
        Ok(())
    } else {
        Err(error_page(
            state,
            StatusCode::NOT_FOUND,
            "Not available",
            "No event sink is offered to this organisation. Ask your Forest operator to set one up.",
        ))
    }
}

/// The session caches the user's role, and a send must not outlive a
/// demotion, so sends re-read the role from forest with the user's own token.
/// Definition changes need no re-check: Forest authorises them itself.
async fn require_fresh_admin(
    state: &AppState,
    session: &Session,
    org: &str,
) -> Result<(), Response> {
    let orgs = state
        .platform_client
        .list_my_organisations(&session.access_token)
        .await
        .map_err(|e| {
            tracing::warn!(org = %org, error = %e, "re-checking the admin role failed");
            error_page(
                state,
                StatusCode::SERVICE_UNAVAILABLE,
                "Try again",
                "Forest could not confirm your role in this organisation. Try again shortly.",
            )
        })?;
    match orgs.iter().find(|o| o.name == org) {
        Some(o) if o.role == "admin" || o.role == "owner" => Ok(()),
        _ => Err(error_page(
            state,
            StatusCode::FORBIDDEN,
            "Access denied",
            "You must be an admin to manage integrations.",
        )),
    }
}

/// Fixed messages for the `?error=` codes this page redirects with, so no
/// caller-supplied text is ever rendered.
pub(super) fn detail_error_message(code: &str) -> Option<String> {
    match code {
        "not-resendable" => Some("Only failed or skipped deliveries can be resent.".into()),
        _ => None,
    }
}

async fn credential_names(state: &AppState, session: &Session, org: &str) -> Vec<String> {
    let Some(client) = &state.secrets_client else {
        return Vec::new();
    };
    match client.list_secrets(&session.access_token, org).await {
        Ok(secrets) => secrets.into_iter().map(|s| s.name).collect(),
        Err(e) => {
            tracing::warn!(org = %org, error = %e, "listing organisation secrets for an event sink failed");
            Vec::new()
        }
    }
}

fn validate_form(state: &AppState, org: &str, form: &SinkForm) -> Result<(), String> {
    let Some(sink) = state.sink_kinds.get(org, &form.sink) else {
        return Err(format!(
            "The sink '{}' is not offered to this organisation.",
            form.sink
        ));
    };
    if sink.auth.is_some() && form.credential.trim().is_empty() {
        return Err(format!(
            "The sink '{}' sends a credential: choose one of the organisation's secrets.",
            sink.name
        ));
    }
    Ok(())
}

fn rejection(e: &PlatformError) -> Option<String> {
    match e {
        PlatformError::InvalidArgument(m) => Some(m.clone()),
        PlatformError::AlreadyExists(_) => {
            Some("An event sink with this name already exists.".into())
        }
        _ => None,
    }
}

async fn install_page(
    State(state): State<AppState>,
    session: Session,
    Path(org): Path<String>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    require_admin(&state, cached_org)?;
    sinks_client(&state)?;
    require_sinks(&state, &org)?;

    let sinks = state.sink_kinds.for_org(&org);
    let first = sinks.first().expect("checked above");
    let form = EventSinkForm {
        name: String::new(),
        credential: String::new(),
        mapping: first.kind.default_template().to_string(),
        projects: String::new(),
        environments: String::new(),
        event_types: "deployment.*".into(),
    };
    let selected = first.name.clone();
    let credentials = credential_names(&state, &session, &org).await;
    Ok(render_install(
        &state,
        &session,
        &org,
        &selected,
        credentials,
        form,
        None,
        StatusCode::OK,
    ))
}

#[allow(clippy::too_many_arguments)]
fn render_install(
    state: &AppState,
    session: &Session,
    org: &str,
    selected: &str,
    credentials: Vec<String>,
    form: EventSinkForm,
    error: Option<String>,
    status: StatusCode,
) -> Response {
    let page = InstallEventSinkPage {
        chrome: org_chrome(
            state,
            session,
            org,
            format!("Install event sink - {org} - Forest"),
            "Send Forest integration events to a sink".into(),
        ),
        org: org.to_string(),
        csrf_token: session.csrf_token.clone(),
        error,
        sinks: sink_options(state, org, selected),
        credentials,
        secrets_href: secrets_href(org),
        form,
    };
    (
        status,
        Html(crate::views::pages::install_event_sink::render(&page)),
    )
        .into_response()
}

async fn create(
    State(state): State<AppState>,
    session: Session,
    Path(org): Path<String>,
    Form(form): Form<SinkForm>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    require_admin(&state, cached_org)?;
    let client = sinks_client(&state)?;
    require_sinks(&state, &org)?;
    validate_csrf(&session, &form._csrf)?;

    let invalid = |state: &AppState, credentials, error| {
        render_install(
            state,
            &session,
            &org,
            &form.sink,
            credentials,
            form.view(),
            Some(error),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
    };
    if let Err(e) = validate_form(&state, &org, &form) {
        let credentials = credential_names(&state, &session, &org).await;
        return Ok(invalid(&state, credentials, e));
    }

    let created = client
        .create_event_sink(
            &session.access_token,
            &org,
            form.name.trim(),
            form.input(true),
        )
        .await;
    match created {
        Ok(created) => {
            tracing::info!(org = %org, event_sink = %created.id, by = %session.user.user_id, "event sink created");
            Ok(Redirect::to(&integration_href(&org, &created.id)).into_response())
        }
        Err(e) => match rejection(&e) {
            Some(message) => {
                let credentials = credential_names(&state, &session, &org).await;
                Ok(invalid(&state, credentials, message))
            }
            None => Err(platform_error(&state, "create event sink", e)),
        },
    }
}

async fn load(state: &AppState, session: &Session, org: &str, id: &str) -> Result<EventSink, Response> {
    let client = sinks_client(state)?;
    client
        .get_event_sink(&session.access_token, org, id)
        .await
        .map_err(|e| platform_error(state, "get event sink", e))?
        .ok_or_else(|| {
            error_page(
                state,
                StatusCode::NOT_FOUND,
                "Not found",
                "This event sink does not exist.",
            )
        })
}

fn stored_form(sink: &EventSink) -> (String, EventSinkForm) {
    (
        sink.sink.clone(),
        EventSinkForm {
            name: sink.name.clone(),
            credential: sink.credential.clone().unwrap_or_default(),
            mapping: sink.mapping.clone(),
            projects: sink.filters.projects_text(),
            environments: sink.filters.environments_text(),
            event_types: sink.filters.event_types_text(),
        },
    )
}

async fn recent_events(state: &AppState, org: &str) -> Vec<IntegrationEventRecord> {
    let Some(source) = &state.integration_events else {
        return Vec::new();
    };
    match source.recent_events(org, RECENT_EVENTS).await {
        Ok(events) => events,
        Err(e) => {
            tracing::warn!(org = %org, error = %e, "listing integration events for preview failed");
            Vec::new()
        }
    }
}

fn event_label(e: &IntegrationEventRecord) -> String {
    let field = |k: &str| e.payload.get(k).and_then(|v| v.as_str()).unwrap_or("");
    format!(
        "{} · {} {} · {}",
        e.event_type,
        e.project,
        field("environment"),
        field("occurred_at")
    )
}

fn pick_event(events: &[IntegrationEventRecord], org: &str, id: &str) -> IntegrationEventRecord {
    events
        .iter()
        .find(|e| e.id == id)
        .or_else(|| events.first())
        .cloned()
        .unwrap_or_else(|| fixture_event(org))
}

struct DetailState {
    sink: String,
    form: EventSinkForm,
    form_error: Option<String>,
    preview: Option<PreviewView>,
    selected_event: String,
    status: StatusCode,
}

async fn render_detail(
    state: &AppState,
    session: &Session,
    org: &str,
    integration: &EventSink,
    detail: DetailState,
    query: DetailQuery,
) -> Result<Response, Response> {
    let events = recent_events(state, org).await;
    let deliveries = match &state.event_deliveries {
        Some(store) => store
            .list_deliveries(&integration.id, DELIVERY_ROWS)
            .await
            .map_err(|e| internal_error(state, "list event deliveries", &e))?,
        None => Vec::new(),
    };
    let using_fixture = events.is_empty();
    let options: Vec<EventOption> = if using_fixture {
        let f = fixture_event(org);
        vec![EventOption {
            label: format!("Example · {}", event_label(&f)),
            id: f.id,
            selected: true,
        }]
    } else {
        events
            .iter()
            .enumerate()
            .map(|(i, e)| EventOption {
                id: e.id.clone(),
                label: event_label(e),
                selected: e.id == detail.selected_event
                    || (i == 0 && !events.iter().any(|e| e.id == detail.selected_event)),
            })
            .collect()
    };

    let page = EventSinkDetailPage {
        chrome: org_chrome(
            state,
            session,
            org,
            format!("{} - Integrations - Forest", integration.name),
            "Event sink settings".into(),
        ),
        org: org.to_string(),
        csrf_token: session.csrf_token.clone(),
        id: integration.id.clone(),
        revision: integration.revision,
        enabled: integration.enabled,
        sink_endpoint: state
            .sink_kinds
            .get(org, &detail.sink)
            .map(|s| s.endpoint.clone()),
        sinks: sink_options(state, org, &detail.sink),
        credentials: credential_names(state, session, org).await,
        secrets_href: secrets_href(org),
        sink_name: detail.sink,
        form: detail.form,
        form_error: detail.form_error,
        saved: query.saved.is_some(),
        test_queued: query.test.is_some(),
        error: query.error.as_deref().and_then(detail_error_message),
        events: options,
        using_fixture,
        preview: detail.preview,
        deliveries: deliveries.iter().map(DeliveryView::from_delivery).collect(),
    };
    Ok((
        detail.status,
        Html(crate::views::pages::event_sink_detail::render(&page)),
    )
        .into_response())
}

pub(super) async fn detail_page(
    state: &AppState,
    session: &Session,
    org: &str,
    integration: &EventSink,
    query: DetailQuery,
) -> Result<Response, Response> {
    let (sink, form) = stored_form(integration);
    render_detail(
        state,
        session,
        org,
        integration,
        DetailState {
            sink,
            form,
            form_error: None,
            preview: None,
            selected_event: String::new(),
            status: StatusCode::OK,
        },
        query,
    )
    .await
}

async fn update(
    State(state): State<AppState>,
    session: Session,
    Path((org, id)): Path<(String, String)>,
    Form(form): Form<SinkForm>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    require_admin(&state, cached_org)?;
    let client = sinks_client(&state)?;
    validate_csrf(&session, &form._csrf)?;
    let integration = load(&state, &session, &org, &id).await?;

    let error = match validate_form(&state, &org, &form) {
        Err(e) => Some(e),
        Ok(()) => match client
            .update_event_sink(
                &session.access_token,
                &org,
                &integration.name,
                form.input(integration.enabled),
                form.revision,
            )
            .await
        {
            Ok(_) => None,
            Err(e) => match rejection(&e) {
                Some(message) => Some(message),
                None => return Err(platform_error(&state, "update event sink", e)),
            },
        },
    };
    if let Some(error) = error {
        let mut view = form.view();
        view.name = integration.name.clone();
        return render_detail(
            &state,
            &session,
            &org,
            &integration,
            DetailState {
                sink: form.sink.clone(),
                form: view,
                form_error: Some(error),
                preview: None,
                selected_event: form.event_id.clone(),
                status: StatusCode::UNPROCESSABLE_ENTITY,
            },
            DetailQuery::default(),
        )
        .await;
    }
    tracing::info!(org = %org, event_sink = %id, by = %session.user.user_id, "event sink updated");
    Ok(Redirect::to(&format!("{}?saved=1", integration_href(&org, &id))).into_response())
}

async fn toggle(
    State(state): State<AppState>,
    session: Session,
    Path((org, id)): Path<(String, String)>,
    Form(form): Form<ToggleForm>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    require_admin(&state, cached_org)?;
    let client = sinks_client(&state)?;
    validate_csrf(&session, &form._csrf)?;
    let sink = load(&state, &session, &org, &id).await?;

    let input = EventSinkInput {
        enabled: form.enabled == "true",
        ..sink.input()
    };
    client
        .update_event_sink(&session.access_token, &org, &sink.name, input, None)
        .await
        .map_err(|e| platform_error(&state, "toggle event sink", e))?;
    Ok(Redirect::to(&integration_href(&org, &id)).into_response())
}

async fn delete(
    State(state): State<AppState>,
    session: Session,
    Path((org, id)): Path<(String, String)>,
    Form(form): Form<CsrfForm>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    require_admin(&state, cached_org)?;
    let client = sinks_client(&state)?;
    validate_csrf(&session, &form._csrf)?;
    let sink = load(&state, &session, &org, &id).await?;

    client
        .delete_event_sink(&session.access_token, &org, &sink.name)
        .await
        .map_err(|e| platform_error(&state, "delete event sink", e))?;
    tracing::info!(org = %org, event_sink = %id, by = %session.user.user_id, "event sink deleted");
    Ok(Redirect::to(&integrations_href(&org)).into_response())
}

async fn preview(
    State(state): State<AppState>,
    session: Session,
    Path((org, id)): Path<(String, String)>,
    Form(form): Form<SinkForm>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    require_admin(&state, cached_org)?;
    validate_csrf(&session, &form._csrf)?;
    let integration = load(&state, &session, &org, &id).await?;

    let events = recent_events(&state, &org).await;
    let event = pick_event(&events, &org, &form.event_id);
    let run = mapping::run(&form.mapping, &event.payload);
    let outcome = match run.outcome {
        mapping::MappingOutcome::Payload(payload) => {
            let sink = state.sink_kinds.get(&org, &form.sink);
            let body = match sink.map(|s| s.kind) {
                Some(forage_core::integrations::event_sink::SinkKind::OtlpLogs) => {
                    forage_core::integrations::event_sink::otlp::to_logs_request(
                        &payload,
                        &org,
                        chrono::Utc::now(),
                        false,
                    )
                }
                None => Ok(payload),
            };
            match body {
                Ok(body) => {
                    PreviewOutcome::Payload(serde_json::to_string_pretty(&body).unwrap_or_default())
                }
                Err(e) => PreviewOutcome::Error(e),
            }
        }
        mapping::MappingOutcome::Skip => PreviewOutcome::Skip,
        mapping::MappingOutcome::Error(e) => PreviewOutcome::Error(e),
    };
    let label = if events.is_empty() {
        format!("Example · {}", event_label(&event))
    } else {
        event_label(&event)
    };

    render_detail(
        &state,
        &session,
        &org,
        &integration,
        DetailState {
            sink: form.sink.clone(),
            form: EventSinkForm {
                name: integration.name.clone(),
                ..form.view()
            },
            form_error: None,
            preview: Some(PreviewView {
                event_label: label,
                outcome,
                prints: run.prints,
            }),
            selected_event: event.id.clone(),
            status: StatusCode::OK,
        },
        DetailQuery::default(),
    )
    .await
}

async fn send_test(
    State(state): State<AppState>,
    session: Session,
    Path((org, id)): Path<(String, String)>,
    Form(form): Form<EventForm>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    require_admin(&state, cached_org)?;
    validate_csrf(&session, &form._csrf)?;
    require_fresh_admin(&state, &session, &org).await?;
    let integration = load(&state, &session, &org, &id).await?;
    let Some(deliveries) = &state.event_deliveries else {
        return Err(error_page(
            &state,
            StatusCode::SERVICE_UNAVAILABLE,
            "Not available",
            "Event delivery is not configured on this Forest.",
        ));
    };

    let events = recent_events(&state, &org).await;
    let event = pick_event(&events, &org, &form.event_id);
    deliveries
        .enqueue_test(&integration.id, &event)
        .await
        .map_err(|e| internal_error(&state, "enqueue test delivery", &e))?;
    tracing::info!(org = %org, integration = %id, event = %event.id, by = %session.user.user_id, "event sink test delivery queued");
    Ok(Redirect::to(&format!("{}?test=1", integration_href(&org, &id))).into_response())
}

async fn resend(
    State(state): State<AppState>,
    session: Session,
    Path((org, id, delivery)): Path<(String, String, String)>,
    Form(form): Form<CsrfForm>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    require_admin(&state, cached_org)?;
    validate_csrf(&session, &form._csrf)?;
    require_fresh_admin(&state, &session, &org).await?;
    let integration = load(&state, &session, &org, &id).await?;
    let Some(deliveries) = &state.event_deliveries else {
        return Ok(Redirect::to(&integrations_href(&org)).into_response());
    };
    match deliveries
        .resend(&integration.id, &delivery, &session.user.username)
        .await
    {
        Ok(()) => Ok(Redirect::to(&integration_href(&org, &id)).into_response()),
        Err(IntegrationError::NotFound(_) | IntegrationError::InvalidInput(_)) => Ok(Redirect::to(
            &format!("{}?error=not-resendable", integration_href(&org, &id)),
        )
        .into_response()),
        Err(e) => Err(internal_error(&state, "resend event delivery", &e)),
    }
}
