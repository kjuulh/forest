/// A guess from the key's name, used only to warn about a raw value. What
/// Forest withholds stays declared (`sensitive_keys`, type fields), never
/// guessed from this.
pub fn looks_sensitive(key: &str) -> bool {
    const LAST: &[&str] = &[
        "secret",
        "secrets",
        "token",
        "tokens",
        "password",
        "passwd",
        "passphrase",
        "key",
        "apikey",
        "credential",
        "credentials",
        "pat",
    ];
    const ANYWHERE: &[&str] = &["secret", "password", "passwd", "credential", "credentials"];
    const ABOUT_IT: &[&str] = &[
        "name", "id", "path", "file", "arn", "url", "ref", "type", "version", "length",
    ];

    let words = words(key);
    let Some(last) = words.last() else {
        return false;
    };
    if LAST.contains(&last.as_str()) {
        return true;
    }
    // A list of URLs, paths, files or refs can carry credentials itself.
    const ABOUT_THEM: &[&str] = &["names", "ids", "arns", "types", "versions", "lengths"];
    let about_it = ABOUT_IT.contains(&last.as_str()) || ABOUT_THEM.contains(&last.as_str());
    !about_it && words.iter().any(|w| ANYWHERE.contains(&w.as_str()))
}

fn words(key: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut previous_lower = false;
    for c in key.chars() {
        if !c.is_ascii_alphanumeric() {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            previous_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && previous_lower && !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
        previous_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        current.push(c.to_ascii_lowercase());
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::looks_sensitive;

    #[test]
    fn credential_keys_look_sensitive() {
        for key in [
            "aws_secret_access_key",
            "git_token",
            "provider_token",
            "forest_token",
            "dash0-auth-token",
            "client_secret",
            "db_password",
            "apiKey",
            "API_KEY",
            "ssh.private.key",
            "credentials",
            "secret_value",
            "secret_values",
            "database_credential_urls",
            "secret_paths",
            "github_pat",
        ] {
            assert!(looks_sensitive(key), "{key} should look sensitive");
        }
    }

    #[test]
    fn keys_about_a_credential_or_unrelated_do_not() {
        for key in [
            "aws_access_key_id",
            "git_ssh_key_path",
            "secret_name",
            "secret_payload_versions",
            "secret_names",
            "password_file",
            "region",
            "monkey",
            "token_url",
            "keyring",
            "",
            "__",
        ] {
            assert!(!looks_sensitive(key), "{key} should not look sensitive");
        }
    }
}
