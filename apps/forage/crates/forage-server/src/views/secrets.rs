use forage_core::platform::{OrgSecret, OrgSecretVersion};
use forage_ui::chrome::Chrome;
use forage_ui::format::urlencode;

pub struct UsageRow {
    pub label: String,
    pub detail: String,
}

pub struct SecretRow {
    pub name: String,
    pub version: i64,
    pub updated_at: String,
    pub updated_by: String,
    pub description: String,
    pub rotation: Option<String>,
    pub rotation_due: bool,
    pub latest_disabled: bool,
    pub policy: Vec<String>,
    pub used_by: Vec<UsageRow>,
}

impl SecretRow {
    pub fn from_secret(s: &OrgSecret, integrations: &[String]) -> Self {
        let mut used_by: Vec<UsageRow> = s
            .used_by
            .iter()
            .map(|u| UsageRow {
                label: format!("{} {}", u.kind, u.name),
                detail: u.key.clone(),
            })
            .collect();
        used_by.extend(integrations.iter().map(|name| UsageRow {
            label: format!("integration {name}"),
            detail: "credential".into(),
        }));
        Self {
            name: s.name.clone(),
            version: s.version,
            updated_at: s.updated_at.clone(),
            updated_by: s.updated_by.clone(),
            description: s.description.clone(),
            rotation: s.rotate_after_days.map(|d| format!("every {d} days")),
            rotation_due: s.rotation_due,
            latest_disabled: s.latest_version_disabled,
            policy: s.use_policy.clone(),
            used_by,
        }
    }
}

pub struct OrgSecretsPage {
    pub chrome: Chrome,
    pub org: String,
    pub csrf_token: String,
    pub secrets: Vec<SecretRow>,
    pub can_manage: bool,
    pub saved: Option<String>,
    pub deleted: Option<String>,
    pub error: Option<String>,
    pub new_name: String,
}

pub struct VersionRow {
    pub version: i64,
    pub set_at: String,
    pub set_by: String,
    pub disabled: bool,
    pub disabled_note: String,
}

impl VersionRow {
    pub fn from_version(v: &OrgSecretVersion) -> Self {
        let disabled_note = match (v.disabled_by.is_empty(), v.disabled_at.is_empty()) {
            (false, false) => format!("disabled {} by {}", v.disabled_at, v.disabled_by),
            _ if v.disabled => "disabled".into(),
            _ => String::new(),
        };
        Self {
            version: v.version,
            set_at: v.set_at.clone(),
            set_by: v.set_by.clone(),
            disabled: v.disabled,
            disabled_note,
        }
    }
}

pub struct OrgSecretPage {
    pub chrome: Chrome,
    pub org: String,
    pub csrf_token: String,
    pub secret: SecretRow,
    pub rotate_after_days: String,
    pub policy_text: String,
    pub versions: Vec<VersionRow>,
    pub can_manage: bool,
    pub notice: Option<String>,
    pub error: Option<String>,
}

pub fn secrets_href(org: &str) -> String {
    format!("/orgs/{}/settings/secrets", urlencode(org))
}

pub fn secret_href(org: &str, name: &str) -> String {
    format!("{}/{}", secrets_href(org), urlencode(name))
}

pub fn secret_delete_href(org: &str, name: &str) -> String {
    format!("{}/delete", secret_href(org, name))
}

pub fn secret_settings_href(org: &str, name: &str) -> String {
    format!("{}/settings", secret_href(org, name))
}

pub fn secret_disable_href(org: &str, name: &str, version: i64) -> String {
    format!("{}/versions/{version}/disable", secret_href(org, name))
}
