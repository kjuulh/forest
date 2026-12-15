use std::{fs, path::Path};

use anyhow::{Context, ensure};
use hcl::edit::{
    Span,
    structure::{Attribute, Body},
};

fn literal(attribute: &Attribute) -> anyhow::Result<&str> {
    attribute
        .value
        .as_str()
        .context("expected a literal module source or version")
}

/// Patch only the expression spans. Re-encoding the whole file can change
/// heredocs, template escapes or numbers unrelated to module installation.
pub(super) fn calls(
    file: &Path,
    mut resolve: impl FnMut(&str, Option<&str>) -> anyhow::Result<Option<String>>,
) -> anyhow::Result<()> {
    let mut text = fs::read_to_string(file)?;
    let body: Body = text
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid module configuration"))?;
    let mut edits = Vec::new();
    for block in body.get_blocks("module") {
        let source = block
            .body
            .get_attribute("source")
            .context("missing module source")?;
        let version = block.body.get_attribute("version");
        let Some(local) = resolve(literal(source)?, version.map(literal).transpose()?)? else {
            continue;
        };
        let span = source.value.span().context("missing module source span")?;
        edits.push((span, format!("\"{local}\"")));
        if let Some(version) = version {
            // OpenTofu treats any call with a version as a registry lookup.
            edits.push((
                version.span().context("missing module version span")?,
                String::new(),
            ));
        }
    }
    if !edits.is_empty() {
        edits.sort_unstable_by_key(|(span, _)| std::cmp::Reverse(span.start));
        for (span, value) in edits {
            ensure!(
                text.get(span.clone()).is_some(),
                "invalid module source span"
            );
            text.replace_range(span, &value);
        }
        fs::write(file, text)?;
    }
    Ok(())
}
