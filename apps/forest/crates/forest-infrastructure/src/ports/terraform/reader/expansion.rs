use std::{fmt, marker::PhantomData};

use serde::{Deserialize, Deserializer, de};

use super::Input;

pub(super) fn grants(
    destination: &str,
    environment: &str,
) -> Option<&'static [(&'static str, Input)]> {
    Some(match (destination, environment) {
        ("finance", "finance") => &[
            ("forest-iac-finance-plan", Input::Aws),
            ("forest-cloudflare-finance-plan", Input::Cloudflare),
        ],
        ("platform-dev", "dev") => &[
            ("forest-iac-platform-dev-plan", Input::Aws),
            ("forest-cloudflare-platform-dev-plan", Input::Cloudflare),
            ("forest-platform-dev-inputs-plan", Input::PlatformInputs),
        ],
        ("platform-prod", "prod") => &[
            ("forest-iac-platform-prod-plan", Input::Aws),
            ("forest-cloudflare-platform-prod-plan", Input::Cloudflare),
        ],
        ("core-prod", "prod") => &[
            ("forest-iac-core-prod-plan", Input::Aws),
            ("forest-vercel-core-prod-plan", Input::Vercel),
            ("forest-algolia-core-prod-plan", Input::Algolia),
            ("forest-core-prod-inputs-plan", Input::CoreInputs),
        ],
        _ => return None,
    })
}

pub(super) fn validate_platform_dev_inputs(value: &str) -> anyhow::Result<()> {
    serde_json::from_str::<Object<schema::PlatformDev>>(value)
        .map(|_| ())
        .map_err(|_| anyhow::anyhow!("invalid Platform dev preview inputs"))
}

pub(super) fn validate_core_prod_inputs(value: &str) -> anyhow::Result<()> {
    serde_json::from_str::<Object<schema::CoreProd>>(value)
        .map(|_| ())
        .map_err(|_| anyhow::anyhow!("invalid Core prod preview inputs"))
}

mod schema {
    #![allow(
        dead_code,
        reason = "Private input schemas validate and discard values"
    )]

    use super::{Deserialize, NonBlank, Object};

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(super) struct PlatformDev {
        linear_agent_oauth_credentials: Object<Agents>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Agents {
        engineering: Object<Agent>,
        qa: Object<Agent>,
        groundskeeper: Object<Agent>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Agent {
        client_id: NonBlank,
        client_secret: NonBlank,
        webhook_secret: NonBlank,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(super) struct CoreProd {
        e2e_test_password: NonBlank,
        hubspot_linear_sync_access_token: NonBlank,
        hubspot_linear_sync_client_secret: NonBlank,
        hubspot_linear_sync_linear_api_key: NonBlank,
        linear_api_key: NonBlank,
        linear_webhook_secret: NonBlank,
        incident_io_endpoint: NonBlank,
    }
}

// Serde's derived struct deserializer also accepts positional arrays. Private
// tfvars must be objects, including every nested credentials object.
struct Object<T>(PhantomData<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(Self(PhantomData))
    }
}

impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Object<T> {
    type Value = Self;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a private input object")
    }

    fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<Self, A::Error> {
        T::deserialize(de::value::MapAccessDeserializer::new(map))?;
        Ok(self)
    }
}

struct NonBlank;

impl<'de> Deserialize<'de> for NonBlank {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_str(Self)
    }
}

impl<'de> de::Visitor<'de> for NonBlank {
    type Value = Self;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a nonblank private input string")
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self, E> {
        if value.trim().is_empty() {
            return Err(E::custom("blank private input string"));
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn agent() -> Value {
        json!({
            "client_id": "fixture-id",
            "client_secret": "fixture-secret",
            "webhook_secret": "fixture-webhook",
        })
    }

    fn platform() -> Value {
        json!({"linear_agent_oauth_credentials": {
            "engineering": agent(),
            "qa": agent(),
            "groundskeeper": agent(),
        }})
    }

    fn core() -> Value {
        json!({
            "e2e_test_password": "fixture-password",
            "hubspot_linear_sync_access_token": "fixture-token",
            "hubspot_linear_sync_client_secret": "fixture-secret",
            "hubspot_linear_sync_linear_api_key": "fixture-key",
            "linear_api_key": "fixture-key",
            "linear_webhook_secret": "fixture-secret",
            "incident_io_endpoint": "https://example.invalid/fixture",
        })
    }

    #[test]
    fn platform_requires_exact_objects_for_all_three_agents() {
        let envelope = "linear_agent_oauth_credentials";
        let mut valid = platform();
        valid[envelope]["engineering"]["client_secret"] = json!("escaped\"fixture");
        validate_platform_dev_inputs(&valid.to_string()).unwrap();

        let mut missing = platform();
        missing[envelope].as_object_mut().unwrap().remove("qa");
        let mut extra_agent = platform();
        extra_agent[envelope]["unexpected-agent"] = agent();
        let mut extra_field = platform();
        extra_field[envelope]["qa"]["scope"] = json!("unexpected");
        let mut missing_field = platform();
        missing_field[envelope]["groundskeeper"]
            .as_object_mut()
            .unwrap()
            .remove("client_id");
        for invalid in [
            missing,
            extra_agent,
            extra_field,
            missing_field,
            json!([valid[envelope]]),
            json!({envelope: [agent(), agent(), agent()]}),
            json!({envelope: {
                "engineering": ["id", "secret", "webhook"],
                "qa": agent(),
                "groundskeeper": agent(),
            }}),
        ] {
            assert!(validate_platform_dev_inputs(&invalid.to_string()).is_err());
        }
        for invalid in [json!(" \n"), json!(false), Value::Null] {
            let mut vars = platform();
            vars[envelope]["qa"]["webhook_secret"] = invalid;
            assert!(validate_platform_dev_inputs(&vars.to_string()).is_err());
        }
    }

    #[test]
    fn core_prod_requires_the_incident_endpoint_and_forbids_dev_gateway_keys() {
        validate_core_prod_inputs(&core().to_string()).unwrap();
        let mut missing = core();
        missing
            .as_object_mut()
            .unwrap()
            .remove("incident_io_endpoint");
        let mut dev_gateway = core();
        dev_gateway["restore_data_dev_gateway_keys"] = json!({
            "understory_agent_gateway_key": "fixture",
            "api_tracking_data_gateway_key": "fixture",
        });
        assert!(validate_core_prod_inputs(&missing.to_string()).is_err());
        assert!(validate_core_prod_inputs(&dev_gateway.to_string()).is_err());
        for invalid in [json!(""), json!(12), json!({"url": "fixture"})] {
            let mut vars = core();
            vars["incident_io_endpoint"] = invalid;
            assert!(validate_core_prod_inputs(&vars.to_string()).is_err());
        }
    }

    #[test]
    fn duplicate_fields_and_untrusted_text_never_escape_validation() {
        let prod = core().to_string();
        let duplicate_prod = format!("{{\"linear_api_key\":\"alternate\",{}", &prod[1..]);
        assert!(validate_core_prod_inputs(&duplicate_prod).is_err());

        let platform = platform().to_string();
        let duplicate_credential = platform.replacen(
            "\"client_id\":",
            r#""client_\u0069d":"alternate","client_id":"#,
            1,
        );
        assert!(validate_platform_dev_inputs(&duplicate_credential).is_err());
        let duplicate_envelope = format!(
            "{{\"linear_agent_oauth_credentials\":{},{}",
            serde_json::from_str::<Value>(&platform).unwrap()["linear_agent_oauth_credentials"],
            &platform[1..],
        );
        assert!(validate_platform_dev_inputs(&duplicate_envelope).is_err());

        let core_error =
            validate_core_prod_inputs(&format!("{{\"sentinel-field\":true,{}", &prod[1..]))
                .unwrap_err();
        let platform_error = validate_platform_dev_inputs(&platform.replacen(
            "\"client_id\":",
            "\"sentinel-field\":",
            1,
        ))
        .unwrap_err();
        for error in [core_error, platform_error] {
            assert!(!format!("{error:?}").contains("sentinel-field"));
        }
    }
}
