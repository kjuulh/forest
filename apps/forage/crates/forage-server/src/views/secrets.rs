use forage_core::platform::OrgSecret;
use forage_ui::chrome::Chrome;
use forage_ui::format::urlencode;

pub struct SecretRow {
    pub name: String,
    pub version: i64,
    pub updated_at: String,
    pub updated_by: String,
}

impl SecretRow {
    pub fn from_secret(s: &OrgSecret) -> Self {
        Self {
            name: s.name.clone(),
            version: s.version,
            updated_at: s.updated_at.clone(),
            updated_by: s.updated_by.clone(),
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

pub fn secrets_href(org: &str) -> String {
    format!("/orgs/{}/settings/secrets", urlencode(org))
}

pub fn secret_delete_href(org: &str, name: &str) -> String {
    format!("{}/{}/delete", secrets_href(org), urlencode(name))
}
