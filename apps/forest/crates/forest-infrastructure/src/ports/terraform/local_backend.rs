use std::{ops::Range, path::Path};

use anyhow::{Context, ensure};
use hcl::edit::{Span, parser::parse_body};
use serde_json::Value;

/// Use OpenTofu's implicit local backend in the staged root, including when
/// the source overrides a legacy remote backend. Keep the rest of the root
/// intact; nothing is written back to the artifact.
pub async fn use_disposable_backend(root: &Path) -> anyhow::Result<()> {
    let mut files = tokio::fs::read_dir(root).await?;
    while let Some(file) = files.next_entry().await? {
        if !file.file_type().await?.is_file() {
            continue;
        }
        let name = file.file_name();
        let Some(name) = name.to_str() else { continue };
        let json = name.ends_with(".tf.json") || name.ends_with(".tofu.json");
        if !json && !name.ends_with(".tf") && !name.ends_with(".tofu") {
            continue;
        }
        let path = file.path();
        let mut text = tokio::fs::read_to_string(&path).await?;
        if json {
            if let Some(text) = without_json_backend(&text)? {
                tokio::fs::write(path, text).await?;
            }
        } else {
            let spans = backend_spans(&text)?;
            if !spans.is_empty() {
                for span in spans.into_iter().rev() {
                    text.replace_range(span, "");
                }
                tokio::fs::write(path, text).await?;
            }
        }
    }
    Ok(())
}

fn backend_spans(text: &str) -> anyhow::Result<Vec<Range<usize>>> {
    let body = parse_body(text).map_err(|_| anyhow::anyhow!("invalid Terraform root HCL"))?;
    let mut spans = Vec::new();
    for block in body.get_blocks("terraform") {
        ensure!(!block.is_labeled(), "invalid Terraform block");
        for backend in ["backend", "cloud"] {
            for block in block.body.get_blocks(backend) {
                spans.push(block.span().context("missing Terraform backend location")?);
            }
        }
    }
    spans.sort_unstable_by_key(|s| s.start);
    Ok(spans)
}

fn without_json_backend(text: &str) -> anyhow::Result<Option<Vec<u8>>> {
    let mut config: Value =
        serde_json::from_str(text).map_err(|_| anyhow::anyhow!("invalid Terraform root JSON"))?;
    let Some(terraform) = config.get_mut("terraform") else {
        return Ok(None);
    };
    let blocks = match terraform {
        Value::Array(values) => values.as_mut_slice(),
        Value::Object(_) => std::slice::from_mut(terraform),
        _ => anyhow::bail!("invalid Terraform block"),
    };
    let mut changed = false;
    for block in blocks {
        let block = block.as_object_mut().context("invalid Terraform block")?;
        changed |= block.remove("cloud").is_some();
        changed |= block.remove("backend").is_some();
    }
    if changed {
        return Ok(Some(serde_json::to_vec(&config)?));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn aws_style_backend_and_http_override_are_removed_without_losing_provider_constraints() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let main = root.join("providers.tf");
        let overlay = root.join("forest_override.tf");
        tokio::fs::write(
            &main,
            "terraform {\n  backend \"remote\" {}\n  required_providers {}\n}\n",
        )
        .await
        .unwrap();
        tokio::fs::write(
            &overlay,
            "terraform {\n  backend \"http\" {}\n  required_version = \"= 1.13.11\"\n}\n",
        )
        .await
        .unwrap();
        use_disposable_backend(root).await.unwrap();
        let main = tokio::fs::read_to_string(main).await.unwrap();
        let overlay = tokio::fs::read_to_string(overlay).await.unwrap();
        assert!(!main.contains("backend") && !overlay.contains("backend"));
        assert!(main.contains("required_providers") && overlay.contains("= 1.13.11"));
    }

    #[test]
    fn json_cloud_and_backend_are_removed_from_every_terraform_block() {
        let input = r#"{"terraform":[{"cloud":{}},{"backend":{"http":{}},"required_version":"1.13.11"}],"output":{"x":{"value":"kept"}}}"#;
        let bytes = without_json_backend(input).unwrap().unwrap();
        let actual: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            actual,
            serde_json::json!({"terraform":[{}, {"required_version":"1.13.11"}],"output":{"x":{"value":"kept"}}})
        );
    }
}
