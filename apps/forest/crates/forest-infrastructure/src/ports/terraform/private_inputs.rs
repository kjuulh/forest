use std::{collections::HashSet, fmt, path::Path};

use anyhow::ensure;
use hcl::edit::parser::parse_body;
use serde::{Deserializer, de};
use serde_json::Value;

/// Parse a JSON object without silently collapsing duplicate members or
/// retaining a second copy of the input values.
pub fn private_input_names(json: &str) -> anyhow::Result<HashSet<String>> {
    object_names(json)
        .map_err(|_| anyhow::anyhow!("private Terraform inputs must be a strict JSON object"))
}

fn object_names(json: &str) -> serde_json::Result<HashSet<String>> {
    let mut decoder = serde_json::Deserializer::from_str(json);
    let names = decoder.deserialize_map(Json)?;
    decoder.end()?;
    Ok(names)
}

struct Json;

impl<'de> de::DeserializeSeed<'de> for Json {
    type Value = HashSet<String>;

    fn deserialize<D: Deserializer<'de>>(self, decoder: D) -> Result<Self::Value, D::Error> {
        decoder.deserialize_any(self)
    }
}

impl<'de> de::Visitor<'de> for Json {
    type Value = HashSet<String>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("strict JSON")
    }

    fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut names = HashSet::new();
        while let Some(name) = map.next_key::<String>()? {
            if !names.insert(name) {
                return Err(de::Error::custom("duplicate JSON member"));
            }
            map.next_value_seed(Json)?;
        }
        Ok(names)
    }

    fn visit_seq<S: de::SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
        while seq.next_element_seed(Json)?.is_some() {}
        Ok(HashSet::new())
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(HashSet::new())
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(HashSet::new())
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(HashSet::new())
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(HashSet::new())
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(HashSet::new())
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(HashSet::new())
    }
}

/// Check every declaration, including overrides and shadowed .tf/.tofu
/// variants. Persistent inputs are allowed, but public declarations are not.
pub async fn require_sensitive_inputs(root: &Path, names: &HashSet<String>) -> anyhow::Result<()> {
    let mut found = HashSet::new();
    let mut files = tokio::fs::read_dir(root).await?;
    while let Some(entry) = files.next_entry().await? {
        let filename = entry.file_name();
        let Some(filename) = filename.to_str() else {
            continue;
        };
        let json = filename.ends_with(".tf.json") || filename.ends_with(".tofu.json");
        if filename.starts_with('.')
            || !(json || filename.ends_with(".tf") || filename.ends_with(".tofu"))
        {
            continue;
        }
        let kind = entry.file_type().await?;
        if kind.is_dir() {
            continue;
        }
        ensure!(
            kind.is_file(),
            "private Terraform inputs require regular configuration files"
        );
        let text = tokio::fs::read_to_string(entry.path()).await?;
        if json {
            let error = || anyhow::anyhow!("invalid Terraform root JSON");
            object_names(&text).map_err(|_| error())?;
            let config: Value = serde_json::from_str(&text).map_err(|_| error())?;
            if let Some(vars) = config.get("variable") {
                let blocks = match vars {
                    Value::Array(values) => values.as_slice(),
                    Value::Object(_) => std::slice::from_ref(vars),
                    _ => return Err(error()),
                };
                for block in blocks {
                    for (name, declarations) in block.as_object().ok_or_else(error)? {
                        if let Some(name) = names.get(name) {
                            let declarations = match declarations {
                                Value::Array(values) => values.as_slice(),
                                _ => std::slice::from_ref(declarations),
                            };
                            for decl in declarations {
                                check_sensitive(
                                    name,
                                    decl.get("sensitive").and_then(Value::as_bool),
                                )?;
                                found.insert(name);
                            }
                        }
                    }
                }
            }
        } else {
            let config =
                parse_body(&text).map_err(|_| anyhow::anyhow!("invalid Terraform root HCL"))?;
            for decl in config.get_blocks("variable") {
                let [label] = decl.labels.as_slice() else {
                    continue;
                };
                if let Some(name) = names.get(label.as_str()) {
                    check_sensitive(
                        name,
                        decl.body
                            .get_attribute("sensitive")
                            .and_then(|attr| attr.value.as_bool()),
                    )?;
                    found.insert(name);
                }
            }
        }
    }
    ensure!(
        found.len() == names.len(),
        "private Terraform inputs require a declaration for every bound variable"
    );
    Ok(())
}

fn check_sensitive(name: &str, sensitive: Option<bool>) -> anyhow::Result<()> {
    ensure!(
        sensitive == Some(true),
        "private Terraform variable '{name}' requires literal sensitive = true"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn private_inputs_accept_persistent_and_ephemeral_sensitive_variables() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("main.tf"),
            "variable \"durable\" { sensitive = true }\n",
        )
        .unwrap();
        std::fs::write(
            root.path().join("vars.tf.json"),
            r#"{"variable":{"temporary":{"sensitive":true,"ephemeral":true}}}"#,
        )
        .unwrap();

        require_sensitive_inputs(
            root.path(),
            &HashSet::from(["durable".into(), "temporary".into()]),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn private_inputs_reject_public_overrides_and_undeclared_variables() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("main.tf"),
            "variable \"bound\" { sensitive = true }\n",
        )
        .unwrap();
        let missing = require_sensitive_inputs(root.path(), &HashSet::from(["missing".into()]))
            .await
            .unwrap_err();
        assert!(
            missing
                .to_string()
                .contains("declaration for every bound variable")
        );

        let override_path = root.path().join("override.tofu.json");
        for declaration in [
            r#"{"variable":{"bound":{"ephemeral":true}}}"#,
            r#"{"variable":{"bound":{"sensitive":false}}}"#,
            r#"{"variable":{"bound":{"sensitive":"${true}"}}}"#,
        ] {
            std::fs::write(&override_path, declaration).unwrap();
            let public = require_sensitive_inputs(root.path(), &HashSet::from(["bound".into()]))
                .await
                .unwrap_err();
            assert!(
                public
                    .to_string()
                    .contains("requires literal sensitive = true")
            );
        }
    }

    #[test]
    fn private_grants_refuse_non_objects_and_duplicate_members_without_echoing_values() {
        for invalid in [
            r#"["must-not-print"]"#,
            r#"{"a":"must-not-print","a":false}"#,
            r#"{"a":[{"b":"must-not-print","b":true}]}"#,
            r#"{"a":"must-not-print"} garbage"#,
        ] {
            let error = private_input_names(invalid).unwrap_err();
            assert!(!error.to_string().contains("must-not-print"));
        }
        let names = private_input_names(
            r#"{"one":{"s":"escaped\nline"},"two":[null,3.2,true,"${literal}"]}"#,
        )
        .unwrap();
        assert_eq!(names, HashSet::from(["one".into(), "two".into()]));
    }
}
