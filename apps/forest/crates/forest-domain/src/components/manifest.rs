use forest_manifest::ComponentShape;

pub fn shape(manifest: &str) -> anyhow::Result<&'static str> {
    const MAX_MANIFEST_SIZE: usize = 64 * 1024;
    if manifest.len() > MAX_MANIFEST_SIZE {
        anyhow::bail!(
            "manifest exceeds maximum size of {MAX_MANIFEST_SIZE} bytes (got {})",
            manifest.len()
        );
    }
    let parsed =
        forest_manifest::parse(manifest).map_err(|e| anyhow::anyhow!("invalid manifest: {e:?}"))?;
    Ok(match parsed.shape {
        ComponentShape::Component => "component",
        ComponentShape::HybridComponent => "hybrid_component",
        ComponentShape::ToolBinary => "tool_binary",
        ComponentShape::ToolExternal => "tool_external",
    })
}

pub fn hash(manifest: &str) -> anyhow::Result<String> {
    forest_manifest::hash::manifest_hash(manifest)
        .map_err(|e| anyhow::anyhow!("hashing manifest: {e:?}"))
}
