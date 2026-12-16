use std::{io::ErrorKind, ops::Range, path::Path};

use anyhow::{Context, ensure};
use hcl::edit::{Span, parser::parse_body};
use serde_json::Value;
use tokio::io::AsyncWriteExt;

/// Bind a staged root to Forest state. The runner supplies connection settings
/// through TF_HTTP_*; no source backend settings reach initialization.
pub async fn use_forest_backend(root: &Path) -> anyhow::Result<()> {
    use_disposable_backend(root).await?;
    // Use the same name when staging the plan and the apply without taking
    // over a tracked override or letting a .tofu counterpart shadow it.
    let mut index = 0;
    loop {
        let path = root.join(format!("forest_backend_{index}_override.tf"));
        index += 1;
        if tokio::fs::try_exists(path.with_extension("tofu")).await? {
            continue;
        }
        let mut file = match tokio::fs::File::create_new(path).await {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            result => result.context("create Forest backend override")?,
        };
        file.write_all(b"terraform {\n  backend \"http\" {}\n}\n")
            .await?;
        return file.flush().await.context("flush Forest backend override");
    }
}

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

    #[tokio::test]
    async fn forest_binds_roots_with_or_without_a_tracked_override_to_http() -> anyhow::Result<()> {
        for (cloud, tracked_override) in [(false, false), (true, false), (true, true)] {
            let temp = tempfile::tempdir()?;
            let root = temp.path();
            let config = root.join("main.tf.json");
            let expected = serde_json::json!({"terraform":{"required_version":">= 1.0"}});
            let mut source = expected.clone();
            if cloud {
                source["terraform"]["cloud"] = serde_json::json!({"organization":"legacy"});
            }
            tokio::fs::write(&config, serde_json::to_vec(&source)?).await?;
            let tracked = root.join("forest_backend_0_override.tofu");
            if tracked_override {
                tokio::fs::write(
                    &tracked,
                    "terraform {\n  backend \"http\" {}\n  required_providers {}\n}\n",
                )
                .await?;
            }

            use_forest_backend(root).await?;

            let actual: Value = serde_json::from_slice(&tokio::fs::read(config).await?)?;
            assert_eq!(actual, expected);
            if tracked_override {
                let text = tokio::fs::read_to_string(tracked).await?;
                assert!(text.contains("required_providers {}"));
                assert!(backend_spans(&text)?.is_empty());
            }
            let mut http = 0;
            let mut entries = tokio::fs::read_dir(root).await?;
            while let Some(entry) = entries.next_entry().await? {
                let name = entry.file_name();
                let name = name.to_str().unwrap();
                if name.starts_with("forest_backend_") && name.ends_with("_override.tf") {
                    let text = tokio::fs::read_to_string(entry.path()).await?;
                    assert_eq!(text, "terraform {\n  backend \"http\" {}\n}\n");
                    http += 1;
                }
            }
            assert_eq!(http, 1);
        }
        Ok(())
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
