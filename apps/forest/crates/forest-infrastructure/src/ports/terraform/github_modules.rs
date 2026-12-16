use std::time::Duration;

use anyhow::{Context, ensure};
use base64::Engine;
use serde::Deserialize;

const API: &str = "https://api.github.com";
const TIMEOUT: Duration = Duration::from_secs(30);
const SSH_PREFIXES: [&str; 2] = ["git@github.com:", "ssh://git@github.com/"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppCredentials {
    app_id: u64,
    installation_id: u64,
    private_key: String,
}

fn signing_key(pem: &str) -> anyhow::Result<ring::signature::RsaKeyPair> {
    let pem = pem.replace("\\n", "\n");
    let body: String = pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(body.trim())
        .map_err(|_| anyhow::anyhow!("private_key is not a PEM private key"))?;
    if pem.contains("BEGIN RSA PRIVATE KEY") {
        ring::signature::RsaKeyPair::from_der(&der)
    } else {
        ring::signature::RsaKeyPair::from_pkcs8(&der)
    }
    .map_err(|_| anyhow::anyhow!("private_key is not an RSA private key"))
}

fn app_jwt(app_id: u64, key: &ring::signature::RsaKeyPair, now: i64) -> anyhow::Result<String> {
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = b64.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = b64.encode(
        serde_json::json!({ "iat": now - 60, "exp": now + 540, "iss": app_id.to_string() })
            .to_string(),
    );
    let input = format!("{header}.{claims}");
    let mut signature = vec![0; key.public().modulus_len()];
    key.sign(
        &ring::signature::RSA_PKCS1_SHA256,
        &ring::rand::SystemRandom::new(),
        input.as_bytes(),
        &mut signature,
    )
    .map_err(|_| anyhow::anyhow!("sign the GitHub App JWT"))?;
    Ok(format!("{input}.{}", b64.encode(signature)))
}

#[derive(Deserialize)]
struct InstallationToken {
    token: String,
    #[serde(default)]
    permissions: std::collections::BTreeMap<String, String>,
}

/// Errors never include the token or the key.
pub async fn installation_token(credentials: &str) -> anyhow::Result<String> {
    installation_token_from(API, credentials).await
}

async fn installation_token_from(api: &str, credentials: &str) -> anyhow::Result<String> {
    let credentials: AppCredentials = serde_json::from_str(credentials).map_err(|_| {
        anyhow::anyhow!(
            "the GitHub App secret must be a JSON object with app_id, installation_id and private_key"
        )
    })?;
    let key = signing_key(&credentials.private_key)?;
    let jwt = app_jwt(credentials.app_id, &key, chrono::Utc::now().timestamp())?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIMEOUT)
        .build()
        .context("GitHub client")?;
    let response = client
        .post(format!(
            "{api}/app/installations/{}/access_tokens",
            credentials.installation_id
        ))
        .bearer_auth(jwt)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "Forest")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("Content-Type", "application/json")
        .body(r#"{"permissions":{"contents":"read"}}"#)
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("GitHub installation token request: {}", e.without_url()))?;
    let status = response.status();
    ensure!(
        status == reqwest::StatusCode::CREATED,
        "GitHub installation token request: HTTP {status}"
    );
    let body = response
        .bytes()
        .await
        .map_err(|e| anyhow::anyhow!("GitHub installation token response: {}", e.without_url()))?;
    let token: InstallationToken = serde_json::from_slice(&body)
        .map_err(|_| anyhow::anyhow!("GitHub installation token response is not a token"))?;
    ensure!(
        token.permissions.values().all(|access| access == "read"),
        "GitHub returned a module token with write access"
    );
    ensure!(
        !token.token.is_empty()
            && token
                .token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)),
        "GitHub returned an unexpected token"
    );
    Ok(token.token)
}

pub fn git_basic_auth(token: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{token}"))
}

pub fn git_env(token: &str) -> Vec<(String, String)> {
    let basic = git_basic_auth(token);
    let mut config = vec![(
        "http.https://github.com/.extraHeader".to_owned(),
        format!("Authorization: Basic {basic}"),
    )];
    for prefix in SSH_PREFIXES {
        config.push((
            "url.https://github.com/.insteadOf".to_owned(),
            (*prefix).to_owned(),
        ));
    }
    let mut env = vec![("GIT_CONFIG_COUNT".to_owned(), config.len().to_string())];
    for (index, (key, value)) in config.into_iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{index}"), key));
        env.push((format!("GIT_CONFIG_VALUE_{index}"), value));
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_KEY: &str = include_str!("github_modules/test_key.pem");

    #[test]
    fn a_pkcs1_key_signs_a_verifiable_app_jwt() {
        let key = signing_key(TEST_KEY).unwrap();
        let jwt = app_jwt(42, &key, 1_000_000).unwrap();
        let (input, signature) = jwt.rsplit_once('.').unwrap();
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let public = ring::signature::UnparsedPublicKey::new(
            &ring::signature::RSA_PKCS1_2048_8192_SHA256,
            key.public().as_ref(),
        );
        public
            .verify(input.as_bytes(), &b64.decode(signature).unwrap())
            .unwrap();
        let claims: serde_json::Value =
            serde_json::from_slice(&b64.decode(input.split('.').nth(1).unwrap()).unwrap()).unwrap();
        assert_eq!(
            claims,
            serde_json::json!({ "iat": 999_940, "exp": 1_000_540, "iss": "42" })
        );
    }

    #[test]
    fn escaped_newlines_from_a_single_line_secret_still_parse() {
        assert!(signing_key(&TEST_KEY.replace('\n', "\\n")).is_ok());
    }

    #[test]
    fn git_sends_the_token_as_a_github_header_and_never_in_a_url() {
        let env = git_env("ghs_1.eyJ.sig-_");
        assert_eq!(env[0], ("GIT_CONFIG_COUNT".into(), "3".into()));
        assert_eq!(
            env[1..3],
            [
                (
                    "GIT_CONFIG_KEY_0".into(),
                    "http.https://github.com/.extraHeader".into()
                ),
                (
                    "GIT_CONFIG_VALUE_0".into(),
                    format!(
                        "Authorization: Basic {}",
                        base64::engine::general_purpose::STANDARD
                            .encode("x-access-token:ghs_1.eyJ.sig-_")
                    )
                ),
            ]
        );
        let rewrites: Vec<_> = env[3..]
            .chunks(2)
            .map(|kv| (kv[0].1.as_str(), kv[1].1.as_str()))
            .collect();
        assert_eq!(
            rewrites,
            [
                ("url.https://github.com/.insteadOf", "git@github.com:"),
                ("url.https://github.com/.insteadOf", "ssh://git@github.com/"),
            ]
        );
        assert!(env.iter().all(|(_, v)| !v.contains("ghs_")));
    }

    #[tokio::test]
    async fn malformed_credentials_are_refused_without_contacting_github() {
        let error = installation_token_from("http://127.0.0.1:9", r#"{"app_id":1}"#)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("app_id, installation_id and private_key")
        );
    }
}
