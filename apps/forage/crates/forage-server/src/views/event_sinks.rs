use forage_core::integrations::event_sink::delivery::{EventDelivery, EventDeliveryStatus};
use forage_ui::chrome::Chrome;

pub struct SinkOption {
    pub name: String,
    pub label: String,
    pub selected: bool,
}

pub struct EventSinkForm {
    pub name: String,
    pub credential: String,
    pub mapping: String,
    pub projects: String,
    pub environments: String,
    pub event_types: String,
}

pub struct InstallEventSinkPage {
    pub chrome: Chrome,
    pub org: String,
    pub csrf_token: String,
    pub error: Option<String>,
    pub sinks: Vec<SinkOption>,
    pub credentials: Vec<String>,
    pub secrets_href: String,
    pub form: EventSinkForm,
}

pub struct EventOption {
    pub id: String,
    pub label: String,
    pub selected: bool,
}

pub enum PreviewOutcome {
    Payload(String),
    Skip,
    Error(String),
}

pub struct PreviewView {
    pub event_label: String,
    pub outcome: PreviewOutcome,
    pub prints: Vec<String>,
}

pub struct DeliveryView {
    pub id: String,
    pub event_id: String,
    pub event_type: String,
    pub status: EventDeliveryStatus,
    pub attempts: i32,
    pub next_attempt: Option<String>,
    pub last_status_code: Option<i32>,
    pub last_error: Option<String>,
    pub is_test: bool,
    pub created_at: String,
}

impl DeliveryView {
    pub fn from_delivery(d: &EventDelivery) -> Self {
        Self {
            id: d.id.clone(),
            event_id: d.event_id.clone(),
            event_type: d.event_type.clone(),
            status: d.status,
            attempts: d.attempts,
            next_attempt: d
                .status
                .is_due_state()
                .then(|| d.next_attempt_at.format("%Y-%m-%d %H:%M:%S").to_string()),
            last_status_code: d.last_status_code,
            last_error: d.last_error.clone(),
            is_test: d.is_test,
            created_at: d.created_at.format("%Y-%m-%d %H:%M:%S").to_string(),
        }
    }

    pub fn can_resend(&self) -> bool {
        matches!(
            self.status,
            EventDeliveryStatus::Failed | EventDeliveryStatus::Skipped
        )
    }
}

pub struct EventSinkDetailPage {
    pub chrome: Chrome,
    pub org: String,
    pub csrf_token: String,
    pub id: String,
    pub revision: i64,
    pub enabled: bool,
    pub sink_name: String,
    pub sink_endpoint: Option<String>,
    pub sinks: Vec<SinkOption>,
    pub credentials: Vec<String>,
    pub secrets_href: String,
    pub form: EventSinkForm,
    pub form_error: Option<String>,
    pub saved: bool,
    pub test_queued: bool,
    pub error: Option<String>,
    pub events: Vec<EventOption>,
    pub using_fixture: bool,
    pub preview: Option<PreviewView>,
    pub deliveries: Vec<DeliveryView>,
}
