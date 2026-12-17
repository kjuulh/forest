use std::fmt::Display;

pub const SECRET_SCHEME: &str = "secret://";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretReference {
    pub organisation: String,
    pub name: String,
    /// `#<key>`: one top-level string field of a secret whose value is a JSON
    /// object.
    pub key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidSecretReference(String);

impl Display for InvalidSecretReference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidSecretReference {}

pub fn is_valid_secret_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub fn is_valid_secret_key(key: &str) -> bool {
    is_valid_secret_name(key)
}

fn is_valid_organisation(organisation: &str) -> bool {
    !organisation.is_empty()
        && organisation
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl SecretReference {
    pub fn new(organisation: &str, name: &str) -> Self {
        Self {
            organisation: organisation.to_string(),
            name: name.to_string(),
            key: None,
        }
    }

    pub fn with_key(mut self, key: &str) -> Self {
        self.key = Some(key.to_string());
        self
    }

    pub fn is_reference(value: &str) -> bool {
        value.starts_with(SECRET_SCHEME)
    }

    /// `None` when the value is not a reference at all. A value that starts
    /// with `secret://` but is malformed is an error, never a plain value, so
    /// a typo cannot reach Terraform as a literal.
    pub fn parse(value: &str) -> Option<Result<Self, InvalidSecretReference>> {
        let rest = value.strip_prefix(SECRET_SCHEME)?;
        let invalid = |why: &str| {
            Some(Err(InvalidSecretReference(format!(
                "'{value}' is not a valid secret reference: {why}; the form is secret://<organisation>/<name>[#<key>]"
            ))))
        };
        let Some((organisation, name)) = rest.split_once('/') else {
            return invalid("it names no secret");
        };
        let (name, key) = match name.split_once('#') {
            Some((name, key)) => (name, Some(key)),
            None => (name, None),
        };
        if !is_valid_organisation(organisation) {
            return invalid(
                "the organisation is empty or has characters other than A-Z, a-z, 0-9, '-', '_' and '.'",
            );
        }
        if !is_valid_secret_name(name) {
            return invalid("a secret name is 1-128 characters of A-Z, a-z, 0-9, '-', '_' and '.'");
        }
        if let Some(key) = key
            && !is_valid_secret_key(key)
        {
            return invalid(
                "a key after '#' is 1-128 characters of A-Z, a-z, 0-9, '-', '_' and '.'",
            );
        }
        let reference = Self::new(organisation, name);
        Some(Ok(match key {
            Some(key) => reference.with_key(key),
            None => reference,
        }))
    }
}

impl Display for SecretReference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{SECRET_SCHEME}{}/{}", self.organisation, self.name)?;
        if let Some(key) = &self.key {
            write!(f, "#{key}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_value_is_not_a_reference() {
        assert_eq!(SecretReference::parse("hunter2"), None);
        assert_eq!(SecretReference::parse(""), None);
        assert_eq!(SecretReference::parse("SECRET://org/x"), None);
    }

    #[test]
    fn a_reference_names_an_organisation_and_a_secret() {
        assert_eq!(
            SecretReference::parse("secret://understory/forest-runs-token"),
            Some(Ok(SecretReference::new("understory", "forest-runs-token")))
        );
        assert_eq!(
            SecretReference::parse("secret://a/b.c_D-1"),
            Some(Ok(SecretReference::new("a", "b.c_D-1")))
        );
    }

    #[test]
    fn a_reference_round_trips_through_its_uri() {
        let r = SecretReference::new("understory", "forest-runs-token");
        assert_eq!(r.to_string(), "secret://understory/forest-runs-token");
        assert_eq!(SecretReference::parse(&r.to_string()), Some(Ok(r)));
    }

    #[test]
    fn a_key_selects_one_field_of_a_json_secret() {
        assert_eq!(
            SecretReference::parse("secret://understory/deployer#secret_key"),
            Some(Ok(
                SecretReference::new("understory", "deployer").with_key("secret_key")
            ))
        );
        let r = SecretReference::new("a", "b").with_key("k.1");
        assert_eq!(r.to_string(), "secret://a/b#k.1");
        assert_eq!(SecretReference::parse(&r.to_string()), Some(Ok(r)));
    }

    #[test]
    fn a_malformed_reference_is_an_error_not_a_plain_value() {
        for bad in [
            "secret://",
            "secret://org",
            "secret://org/",
            "secret:///name",
            "secret://org/a/b",
            "secret://org/name#",
            "secret://org/name#a#b",
            "secret://org/name#has space",
            "secret://org/has space",
            "secret://o rg/name",
        ] {
            assert!(
                matches!(SecretReference::parse(bad), Some(Err(_))),
                "{bad} should be rejected"
            );
        }
        let long = format!("secret://org/{}", "a".repeat(129));
        assert!(matches!(SecretReference::parse(&long), Some(Err(_))));
    }

    #[test]
    fn the_error_names_the_expected_form() {
        let Some(Err(e)) = SecretReference::parse("secret://org") else {
            panic!("expected an error");
        };
        assert!(
            e.to_string()
                .contains("secret://<organisation>/<name>[#<key>]"),
            "{e}"
        );
    }
}
