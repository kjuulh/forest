use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use forage_core::integrations::event_sink::{
    EventFilters, IntegrationEventRecord, fixture_event, mapping,
};
use forage_core::integrations::{
    CreateIntegrationInput, Integration, IntegrationConfig, IntegrationError, IntegrationType,
    validate_integration_name,
};
use serde::Deserialize;

use super::integrations::{
    require_admin, require_integration_store, require_org_membership, validate_csrf,
};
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

    fn config(&self) -> IntegrationConfig {
        IntegrationConfig::EventSink {
            sink: self.sink.clone(),
            mapping: self.mapping.clone(),
            filters: self.filters(),
            credential: Some(self.credential.trim().to_string()).filter(|c| !c.is_empty()),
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
        .event_sinks
        .for_org(org)
        .into_iter()
        .map(|s| SinkOption {
            name: s.name.clone(),
            label: format!("{} ({})", s.name, s.kind.label()),
            selected: s.name == selected,
        })
        .collect()
}

fn require_sinks(state: &AppState, org: &str) -> Result<(), Response> {
    if state.event_deliveries.is_some() && !state.event_sinks.for_org(org).is_empty() {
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

/// The session caches the user's role; a change to which secret a sink
/// sends, or a send, must not outlive a demotion, so mutations re-read the
/// role from forest with the user's own token.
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

fn validate_form(
    state: &AppState,
    org: &str,
    form: &SinkForm,
    credentials: &[String],
) -> Result<(), String> {
    validate_integration_name(&form.name).map_err(|e| e.to_string())?;
    let Some(sink) = state.event_sinks.get(org, &form.sink) else {
        return Err(format!(
            "The sink '{}' is not offered to this organisation.",
            form.sink
        ));
    };
    mapping::compile(&form.mapping).map_err(|e| format!("The mapping does not compile: {e}"))?;
    let credential = form.credential.trim();
    if sink.auth.is_some() && credential.is_empty() {
        return Err(format!(
            "The sink '{}' sends a credential: choose one of the organisation's secrets.",
            sink.name
        ));
    }
    if !credential.is_empty() && !credentials.iter().any(|c| c == credential) {
        return Err(format!(
            "The secret '{credential}' does not exist in this organisation."
        ));
    }
    Ok(())
}

async fn install_page(
    State(state): State<AppState>,
    session: Session,
    Path(org): Path<String>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    require_admin(&state, cached_org)?;
    require_integration_store(&state)?;
    require_sinks(&state, &org)?;

    let sinks = state.event_sinks.for_org(&org);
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
    require_integration_store(&state)?;
    require_sinks(&state, &org)?;
    validate_csrf(&session, &form._csrf)?;
    require_fresh_admin(&state, &session, &org).await?;

    let credentials = credential_names(&state, &session, &org).await;
    if let Err(e) = validate_form(&state, &org, &form, &credentials) {
        return Ok(render_install(
            &state,
            &session,
            &org,
            &form.sink,
            credentials,
            form.view(),
            Some(e),
            StatusCode::UNPROCESSABLE_ENTITY,
        ));
    }

    let store = state.integration_store.as_ref().unwrap();
    let created = store
        .create_integration(&CreateIntegrationInput {
            organisation: org.clone(),
            integration_type: IntegrationType::EventSink,
            name: form.name.clone(),
            config: form.config(),
            created_by: session.user.user_id.clone(),
        })
        .await;
    match created {
        Ok(created) => {
            tracing::info!(org = %org, integration = %created.id, by = %session.user.user_id, "event sink integration created");
            Ok(Redirect::to(&integration_href(&org, &created.id)).into_response())
        }
        Err(IntegrationError::Duplicate(_)) => Ok(render_install(
            &state,
            &session,
            &org,
            &form.sink,
            credentials,
            form.view(),
            Some(format!(
                "An integration named '{}' already exists.",
                form.name
            )),
            StatusCode::UNPROCESSABLE_ENTITY,
        )),
        Err(e) => Err(internal_error(&state, "create event sink", &e)),
    }
}

async fn load(state: &AppState, org: &str, id: &str) -> Result<Integration, Response> {
    let store = state.integration_store.as_ref().unwrap();
    let integration = store.get_integration(org, id).await.map_err(|_| {
        error_page(
            state,
            StatusCode::NOT_FOUND,
            "Not found",
            "Integration not found.",
        )
    })?;
    if integration.integration_type != IntegrationType::EventSink {
        return Err(error_page(
            state,
            StatusCode::BAD_REQUEST,
            "Not available",
            "This action applies to event sink integrations only.",
        ));
    }
    Ok(integration)
}

fn stored_form(integration: &Integration) -> (String, EventSinkForm) {
    let IntegrationConfig::EventSink {
        sink,
        mapping,
        filters,
        credential,
    } = &integration.config
    else {
        unreachable!("load() only returns event sinks");
    };
    (
        sink.clone(),
        EventSinkForm {
            name: integration.name.clone(),
            credential: credential.clone().unwrap_or_default(),
            mapping: mapping.clone(),
            projects: filters.projects_text(),
            environments: filters.environments_text(),
            event_types: filters.event_types_text(),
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
    integration: &Integration,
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
        enabled: integration.enabled,
        sink_endpoint: state
            .event_sinks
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
    integration: &Integration,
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
    require_integration_store(&state)?;
    validate_csrf(&session, &form._csrf)?;
    require_fresh_admin(&state, &session, &org).await?;
    let integration = load(&state, &org, &id).await?;

    let credentials = credential_names(&state, &session, &org).await;
    if let Err(e) = validate_form(&state, &org, &form, &credentials) {
        return render_detail(
            &state,
            &session,
            &org,
            &integration,
            DetailState {
                sink: form.sink.clone(),
                form: form.view(),
                form_error: Some(e),
                preview: None,
                selected_event: form.event_id.clone(),
                status: StatusCode::UNPROCESSABLE_ENTITY,
            },
            DetailQuery::default(),
        )
        .await;
    }

    let store = state.integration_store.as_ref().unwrap();
    store
        .update_integration_config(&org, &id, &form.name, &form.config())
        .await
        .map_err(|e| internal_error(&state, "update event sink", &e))?;
    tracing::info!(org = %org, integration = %id, by = %session.user.user_id, "event sink integration updated");
    Ok(Redirect::to(&format!("{}?saved=1", integration_href(&org, &id))).into_response())
}

async fn preview(
    State(state): State<AppState>,
    session: Session,
    Path((org, id)): Path<(String, String)>,
    Form(form): Form<SinkForm>,
) -> Result<Response, Response> {
    let cached_org = require_org_membership(&state, &session.user.orgs, &org)?;
    require_admin(&state, cached_org)?;
    require_integration_store(&state)?;
    validate_csrf(&session, &form._csrf)?;
    let integration = load(&state, &org, &id).await?;

    let events = recent_events(&state, &org).await;
    let event = pick_event(&events, &org, &form.event_id);
    let run = mapping::run(&form.mapping, &event.payload);
    let outcome = match run.outcome {
        mapping::MappingOutcome::Payload(payload) => {
            let sink = state.event_sinks.get(&org, &form.sink);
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
            form: form.view(),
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
    require_integration_store(&state)?;
    validate_csrf(&session, &form._csrf)?;
    require_fresh_admin(&state, &session, &org).await?;
    let integration = load(&state, &org, &id).await?;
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
    require_integration_store(&state)?;
    validate_csrf(&session, &form._csrf)?;
    require_fresh_admin(&state, &session, &org).await?;
    let integration = load(&state, &org, &id).await?;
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
