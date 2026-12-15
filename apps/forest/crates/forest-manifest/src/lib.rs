#![doc(html_no_source)]

use std::collections::BTreeMap;

pub mod decision;
pub mod hash;
pub mod names;
pub mod native_asset;

use names::{
    EnvNameError, EnvValueError, NameError, validate_env_name, validate_env_value,
    validate_tool_name,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub kind: ManifestKind,
    pub tool: Option<ToolFacet>,
    pub methods: Vec<String>,
    pub include: Include,
    pub platforms: BTreeMap<PlatformKey, Platform>,
    pub shape: ComponentShape,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Include {
    pub env: BTreeMap<String, String>,
    pub shell: ShellIntegration,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShellIntegration {
    pub init: BTreeMap<String, Vec<String>>,
}

pub const SUPPORTED_SHELLS: &[&str] = &["zsh", "bash", "fish"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestKind {
    Binary,
    External,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolFacet {
    pub name: String,
    pub argv_passthrough: bool,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Os {
    Linux,
    Darwin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Arch {
    Amd64,
    Arm64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PlatformKey {
    pub os: Os,
    pub arch: Arch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Archive {
    None,
    TarGz,
    TarXz,
    TarZst,
    Zip,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Platform {
    pub sha256: String,
    pub size: Option<u64>,
    pub url: Option<String>,
    pub archive: Archive,
    pub binary_in_archive: Option<String>,
    pub archive_sha256: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentShape {
    Component,
    HybridComponent,
    ToolBinary,
    ToolExternal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    InvalidJson(String),
    MissingKind,
    UnknownKind(String),
    ExternalRequiresTool,
    BinaryRequiresMethodsOrTool,
    ExternalCannotDeclareMethods,
    InvalidToolName(NameError),
    InvalidEnvName(String),
    InvalidEnvValue(String),
    UnsupportedShell(String),
    InvalidShellInit(String),
    InvalidArgvPassthrough,
    InvalidPlatformKey(String),
    UnsupportedOs(String),
    UnsupportedArch(String),
    UnsupportedArchive(String),
    InvalidSha256(String),
    InvalidArchiveSha256(String),
    InvalidUrl { url: String, reason: &'static str },
    BinaryKindForbidsField(&'static str),
    ExternalKindRequires(&'static str),
    ArchiveRequiresBinaryInArchive,
    InvalidBinaryInArchive(&'static str),
}

pub fn parse(json: &str) -> Result<Manifest, ManifestError> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| ManifestError::InvalidJson(e.to_string()))?;
    let obj = value
        .as_object()
        .ok_or_else(|| ManifestError::InvalidJson("manifest root must be a JSON object".into()))?;

    let kind = parse_kind(obj.get("kind"))?;

    let tool = obj
        .get("tool")
        .filter(|v| !v.is_null())
        .map(parse_tool_facet)
        .transpose()?;

    let methods = match obj.get("methods") {
        None | Some(serde_json::Value::Null) => Vec::new(),
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or(ManifestError::InvalidJson(
                        "methods[] must be strings".into(),
                    ))
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => {
            return Err(ManifestError::InvalidJson(
                "methods must be an array of strings".into(),
            ));
        }
    };

    let include = parse_include(obj.get("include"))?;

    let shape = derive_shape(kind, tool.is_some(), !methods.is_empty())?;

    let platforms_obj = obj
        .get("platforms")
        .and_then(|v| v.as_object())
        .ok_or_else(|| ManifestError::InvalidJson("platforms must be a JSON object".into()))?;

    let mut platforms = BTreeMap::new();
    for (key, raw) in platforms_obj {
        let pk = parse_platform_key(key)?;
        let platform = parse_platform(raw, kind)?;
        platforms.insert(pk, platform);
    }

    Ok(Manifest {
        kind,
        tool,
        methods,
        include,
        platforms,
        shape,
    })
}

fn parse_include(v: Option<&serde_json::Value>) -> Result<Include, ManifestError> {
    let obj = match v {
        None | Some(serde_json::Value::Null) => return Ok(Include::default()),
        Some(serde_json::Value::Object(o)) => o,
        Some(_) => {
            return Err(ManifestError::InvalidJson(
                "include must be an object".into(),
            ));
        }
    };

    let env = match obj.get("env") {
        None | Some(serde_json::Value::Null) => BTreeMap::new(),
        Some(serde_json::Value::Object(map)) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                validate_env_name(k)
                    .map_err(|_: EnvNameError| ManifestError::InvalidEnvName(k.clone()))?;
                let val = v.as_str().ok_or_else(|| {
                    ManifestError::InvalidJson("include.env values must be strings".into())
                })?;
                validate_env_value(val)
                    .map_err(|_: EnvValueError| ManifestError::InvalidEnvValue(k.clone()))?;
                out.insert(k.clone(), val.to_string());
            }
            out
        }
        Some(_) => {
            return Err(ManifestError::InvalidJson(
                "include.env must be an object".into(),
            ));
        }
    };

    let shell = parse_shell_integration(obj.get("shell"))?;

    Ok(Include { env, shell })
}

fn parse_shell_integration(
    v: Option<&serde_json::Value>,
) -> Result<ShellIntegration, ManifestError> {
    let obj = match v {
        None | Some(serde_json::Value::Null) => return Ok(ShellIntegration::default()),
        Some(serde_json::Value::Object(o)) => o,
        Some(_) => {
            return Err(ManifestError::InvalidJson(
                "include.shell must be an object".into(),
            ));
        }
    };

    let init_obj = match obj.get("init") {
        None | Some(serde_json::Value::Null) => return Ok(ShellIntegration::default()),
        Some(serde_json::Value::Object(m)) => m,
        Some(_) => {
            return Err(ManifestError::InvalidJson(
                "include.shell.init must be an object keyed by shell name".into(),
            ));
        }
    };

    let mut init = BTreeMap::new();
    for (shell, argv) in init_obj {
        if !SUPPORTED_SHELLS.contains(&shell.as_str()) {
            return Err(ManifestError::UnsupportedShell(shell.clone()));
        }
        let arr = argv
            .as_array()
            .ok_or_else(|| ManifestError::InvalidShellInit(shell.clone()))?;
        if arr.is_empty() {
            return Err(ManifestError::InvalidShellInit(shell.clone()));
        }
        let mut args = Vec::with_capacity(arr.len());
        for a in arr {
            let s = a
                .as_str()
                .ok_or_else(|| ManifestError::InvalidShellInit(shell.clone()))?;
            if s.contains('\0') {
                return Err(ManifestError::InvalidShellInit(shell.clone()));
            }
            args.push(s.to_string());
        }
        init.insert(shell.clone(), args);
    }

    Ok(ShellIntegration { init })
}

pub fn derive_shape(
    kind: ManifestKind,
    has_tool: bool,
    has_methods: bool,
) -> Result<ComponentShape, ManifestError> {
    match (kind, has_tool, has_methods) {
        (ManifestKind::Binary, false, false) => Err(ManifestError::BinaryRequiresMethodsOrTool),
        (ManifestKind::Binary, false, true) => Ok(ComponentShape::Component),
        (ManifestKind::Binary, true, false) => Ok(ComponentShape::ToolBinary),
        (ManifestKind::Binary, true, true) => Ok(ComponentShape::HybridComponent),

        (ManifestKind::External, false, _) => Err(ManifestError::ExternalRequiresTool),
        (ManifestKind::External, true, true) => Err(ManifestError::ExternalCannotDeclareMethods),
        (ManifestKind::External, true, false) => Ok(ComponentShape::ToolExternal),
    }
}

fn parse_kind(v: Option<&serde_json::Value>) -> Result<ManifestKind, ManifestError> {
    match v.and_then(|v| v.as_str()) {
        None => Err(ManifestError::MissingKind),
        Some("binary") => Ok(ManifestKind::Binary),
        Some("external") => Ok(ManifestKind::External),
        Some(other) => Err(ManifestError::UnknownKind(other.to_string())),
    }
}

fn parse_tool_facet(v: &serde_json::Value) -> Result<ToolFacet, ManifestError> {
    let obj = v
        .as_object()
        .ok_or_else(|| ManifestError::InvalidJson("tool must be an object".into()))?;

    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ManifestError::InvalidJson("tool.name missing".into()))?
        .to_string();
    validate_tool_name(&name).map_err(ManifestError::InvalidToolName)?;

    let argv_passthrough = obj
        .get("argv_passthrough")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if !argv_passthrough {
        return Err(ManifestError::InvalidArgvPassthrough);
    }

    let description = obj
        .get("description")
        .and_then(|v| v.as_str())
        .map(str::to_string);

    Ok(ToolFacet {
        name,
        argv_passthrough,
        description,
    })
}

fn parse_platform_key(key: &str) -> Result<PlatformKey, ManifestError> {
    let (os_str, arch_str) = key
        .split_once('_')
        .ok_or_else(|| ManifestError::InvalidPlatformKey(key.to_string()))?;
    let os = match os_str {
        "linux" => Os::Linux,
        "darwin" => Os::Darwin,
        other => return Err(ManifestError::UnsupportedOs(other.to_string())),
    };
    let arch = match arch_str {
        "amd64" => Arch::Amd64,
        "arm64" => Arch::Arm64,
        other => return Err(ManifestError::UnsupportedArch(other.to_string())),
    };
    Ok(PlatformKey { os, arch })
}

fn parse_platform(raw: &serde_json::Value, kind: ManifestKind) -> Result<Platform, ManifestError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| ManifestError::InvalidJson("platform entry must be an object".into()))?;

    let sha256 = obj
        .get("sha256")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ManifestError::InvalidSha256("missing".into()))?
        .to_string();
    if !is_sha256_hex(&sha256) {
        return Err(ManifestError::InvalidSha256(sha256));
    }

    let size = obj.get("size").and_then(|v| v.as_u64());

    let url = optional_string(obj, "url")?;
    let archive = match obj.get("archive").and_then(|v| v.as_str()) {
        None | Some("none") => Archive::None,
        Some("tar.gz") => Archive::TarGz,
        Some("tar.xz") => Archive::TarXz,
        Some("tar.zst") => Archive::TarZst,
        Some("zip") => Archive::Zip,
        Some(other) => return Err(ManifestError::UnsupportedArchive(other.to_string())),
    };
    let binary_in_archive = optional_string(obj, "binary_in_archive")?;
    let archive_sha256 = optional_string(obj, "archive_sha256")?;
    if let Some(ref s) = archive_sha256
        && !is_sha256_hex(s)
    {
        return Err(ManifestError::InvalidArchiveSha256(s.clone()));
    }

    match kind {
        ManifestKind::Binary => {
            if url.is_some() {
                return Err(ManifestError::BinaryKindForbidsField("url"));
            }
            if !matches!(archive, Archive::None) {
                return Err(ManifestError::BinaryKindForbidsField("archive"));
            }
            if binary_in_archive.is_some() {
                return Err(ManifestError::BinaryKindForbidsField("binary_in_archive"));
            }
            if archive_sha256.is_some() {
                return Err(ManifestError::BinaryKindForbidsField("archive_sha256"));
            }
        }
        ManifestKind::External => {
            let url_str = url
                .as_deref()
                .ok_or(ManifestError::ExternalKindRequires("url"))?;
            validate_external_url(url_str)?;
            if !matches!(archive, Archive::None) && binary_in_archive.is_none() {
                return Err(ManifestError::ArchiveRequiresBinaryInArchive);
            }
            if let Some(path) = binary_in_archive.as_deref() {
                validate_binary_in_archive(path)?;
            }
        }
    }

    Ok(Platform {
        sha256,
        size,
        url,
        archive,
        binary_in_archive,
        archive_sha256,
    })
}

fn optional_string(
    obj: &serde_json::Map<String, serde_json::Value>,
    field: &'static str,
) -> Result<Option<String>, ManifestError> {
    match obj.get(field) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(ManifestError::InvalidJson(format!(
            "{field} must be a string"
        ))),
    }
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn validate_external_url(url: &str) -> Result<(), ManifestError> {
    if !url.starts_with("https://") {
        return Err(ManifestError::InvalidUrl {
            url: url.to_string(),
            reason: "scheme must be https",
        });
    }
    Ok(())
}

fn validate_binary_in_archive(path: &str) -> Result<(), ManifestError> {
    if path.is_empty() {
        return Err(ManifestError::InvalidBinaryInArchive("empty"));
    }
    if path.len() > 256 {
        return Err(ManifestError::InvalidBinaryInArchive("too long"));
    }
    if path.starts_with('/') {
        return Err(ManifestError::InvalidBinaryInArchive("absolute path"));
    }
    if path.starts_with('~') {
        return Err(ManifestError::InvalidBinaryInArchive("home-expansion"));
    }
    for segment in path.split('/') {
        if segment.is_empty() {
            return Err(ManifestError::InvalidBinaryInArchive("empty segment"));
        }
        if segment == "." || segment == ".." {
            return Err(ManifestError::InvalidBinaryInArchive(
                "dot / dotdot segment",
            ));
        }
        if segment.starts_with('.') {
            return Err(ManifestError::InvalidBinaryInArchive("hidden segment"));
        }
        if segment
            .bytes()
            .any(|b| b == 0 || b == b'\r' || b == b'\n' || b == b'\\')
        {
            return Err(ManifestError::InvalidBinaryInArchive(
                "forbidden byte (NUL/CR/LF/backslash)",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_binary_methods_only_is_component() {
        let s = derive_shape(ManifestKind::Binary, false, true).unwrap();
        assert_eq!(s, ComponentShape::Component);
    }

    #[test]
    fn shape_binary_methods_plus_tool_is_hybrid() {
        let s = derive_shape(ManifestKind::Binary, true, true).unwrap();
        assert_eq!(s, ComponentShape::HybridComponent);
    }

    #[test]
    fn shape_binary_tool_only_is_tool_binary() {
        let s = derive_shape(ManifestKind::Binary, true, false).unwrap();
        assert_eq!(s, ComponentShape::ToolBinary);
    }

    #[test]
    fn shape_binary_no_tool_no_methods_is_rule7_violation() {
        let err = derive_shape(ManifestKind::Binary, false, false).unwrap_err();
        assert_eq!(err, ManifestError::BinaryRequiresMethodsOrTool);
    }

    #[test]
    fn shape_external_tool_only_is_tool_external() {
        let s = derive_shape(ManifestKind::External, true, false).unwrap();
        assert_eq!(s, ComponentShape::ToolExternal);
    }

    #[test]
    fn shape_external_no_tool_is_rule2_violation() {
        let err = derive_shape(ManifestKind::External, false, false).unwrap_err();
        assert_eq!(err, ManifestError::ExternalRequiresTool);
    }

    #[test]
    fn shape_external_with_methods_is_rejected() {
        let err = derive_shape(ManifestKind::External, true, true).unwrap_err();
        assert_eq!(err, ManifestError::ExternalCannotDeclareMethods);
    }

    #[test]
    fn shape_external_no_tool_no_methods_is_rejected() {
        let err = derive_shape(ManifestKind::External, false, true).unwrap_err();
        assert_eq!(err, ManifestError::ExternalRequiresTool);
    }

    #[test]
    fn parses_tool_binary_manifest() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "hello", "argv_passthrough": true},
            "platforms": {
                "linux_amd64": {"sha256": "4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c", "size": 1234567}
            }
        }"#;
        let m = parse(json).unwrap();
        assert_eq!(m.kind, ManifestKind::Binary);
        assert_eq!(m.shape, ComponentShape::ToolBinary);
        assert_eq!(m.tool.as_ref().unwrap().name, "hello");
        assert!(m.methods.is_empty());
        assert_eq!(m.platforms.len(), 1);
    }

    #[test]
    fn parses_hybrid_component_manifest() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "greet", "argv_passthrough": true, "description": "Friendly greeting"},
            "methods": ["greet"],
            "platforms": {
                "linux_amd64": {"sha256": "7e21b87e21b87e21b87e21b87e21b87e21b87e21b87e21b87e21b87e21b87e21"}
            }
        }"#;
        let m = parse(json).unwrap();
        assert_eq!(m.shape, ComponentShape::HybridComponent);
        assert_eq!(m.methods, vec!["greet".to_string()]);
        assert_eq!(
            m.tool.as_ref().unwrap().description.as_deref(),
            Some("Friendly greeting")
        );
    }

    #[test]
    fn parses_tool_binary_with_include_env() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "fungus", "argv_passthrough": true},
            "include": {"env": {"FUNGUS_SERVER": "https://fungus.understory.sh"}},
            "platforms": {
                "darwin_arm64": {"sha256": "4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c"}
            }
        }"#;
        let m = parse(json).unwrap();
        assert_eq!(
            m.include.env.get("FUNGUS_SERVER").map(String::as_str),
            Some("https://fungus.understory.sh")
        );
    }

    #[test]
    fn manifest_without_include_has_empty_env() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "hello", "argv_passthrough": true},
            "platforms": {
                "linux_amd64": {"sha256": "4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c"}
            }
        }"#;
        let m = parse(json).unwrap();
        assert!(m.include.env.is_empty());
        assert!(m.include.shell.init.is_empty());
    }

    fn shell_manifest(body: &str) -> String {
        format!(
            r#"{{
            "kind": "binary",
            "tool": {{"name": "hello", "argv_passthrough": true}},
            "include": {{"shell": {{"init": {body}}}}},
            "platforms": {{
                "linux_amd64": {{"sha256": "4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c"}}
            }}
        }}"#
        )
    }

    #[test]
    fn parses_component_declared_shell_init_per_shell() {
        let m = parse(&shell_manifest(
            r#"{"zsh": ["init", "zsh"], "fish": ["completion", "fish"]}"#,
        ))
        .unwrap();
        assert_eq!(
            m.include.shell.init.get("zsh").map(Vec::as_slice),
            Some(&["init".to_string(), "zsh".to_string()][..])
        );
        assert_eq!(
            m.include.shell.init.get("fish").map(Vec::as_slice),
            Some(&["completion".to_string(), "fish".to_string()][..])
        );
        assert!(!m.include.shell.init.contains_key("bash"));
    }

    #[test]
    fn include_shell_coexists_with_include_env() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "hello", "argv_passthrough": true},
            "include": {
                "env": {"HELLO_SERVER": "https://example.invalid"},
                "shell": {"init": {"bash": ["init", "bash"]}}
            },
            "platforms": {
                "linux_amd64": {"sha256": "4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c"}
            }
        }"#;
        let m = parse(json).unwrap();
        assert_eq!(
            m.include.env.get("HELLO_SERVER").map(String::as_str),
            Some("https://example.invalid")
        );
        assert!(m.include.shell.init.contains_key("bash"));
    }

    #[test]
    fn include_shell_without_init_is_empty_not_an_error() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "hello", "argv_passthrough": true},
            "include": {"shell": {}},
            "platforms": {
                "linux_amd64": {"sha256": "4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c"}
            }
        }"#;
        assert!(parse(json).unwrap().include.shell.init.is_empty());
    }

    #[test]
    fn unknown_shell_name_is_rejected() {
        let err = parse(&shell_manifest(r#"{"zshell": ["init", "zsh"]}"#)).unwrap_err();
        assert_eq!(err, ManifestError::UnsupportedShell("zshell".into()));
    }

    #[test]
    fn empty_shell_init_argv_is_rejected() {
        let err = parse(&shell_manifest(r#"{"zsh": []}"#)).unwrap_err();
        assert_eq!(err, ManifestError::InvalidShellInit("zsh".into()));
    }

    #[test]
    fn non_string_shell_init_argv_is_rejected() {
        let err = parse(&shell_manifest(r#"{"zsh": ["init", 3]}"#)).unwrap_err();
        assert_eq!(err, ManifestError::InvalidShellInit("zsh".into()));
        let err = parse(&shell_manifest(r#"{"zsh": "init zsh"}"#)).unwrap_err();
        assert_eq!(err, ManifestError::InvalidShellInit("zsh".into()));
    }

    #[test]
    fn nul_in_shell_init_argv_is_rejected() {
        let err = parse(&shell_manifest(r#"{"zsh": ["init", "z\u0000sh"]}"#)).unwrap_err();
        assert_eq!(err, ManifestError::InvalidShellInit("zsh".into()));
    }

    #[test]
    fn non_object_include_shell_is_rejected() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "hello", "argv_passthrough": true},
            "include": {"shell": "zsh"},
            "platforms": {
                "linux_amd64": {"sha256": "4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c"}
            }
        }"#;
        assert!(matches!(
            parse(json).unwrap_err(),
            ManifestError::InvalidJson(_)
        ));
    }

    #[test]
    fn every_supported_shell_is_accepted() {
        for shell in SUPPORTED_SHELLS {
            let m = parse(&shell_manifest(&format!(r#"{{"{shell}": ["init"]}}"#))).unwrap();
            assert!(m.include.shell.init.contains_key(*shell), "{shell}");
        }
    }

    #[test]
    fn empty_include_object_is_ok() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "hello", "argv_passthrough": true},
            "include": {},
            "platforms": {
                "linux_amd64": {"sha256": "4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c"}
            }
        }"#;
        assert!(parse(json).unwrap().include.env.is_empty());
    }

    #[test]
    fn rejects_invalid_env_name() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "hello", "argv_passthrough": true},
            "include": {"env": {"1BAD": "x"}},
            "platforms": {
                "linux_amd64": {"sha256": "4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c"}
            }
        }"#;
        let err = parse(json).unwrap_err();
        assert_eq!(err, ManifestError::InvalidEnvName("1BAD".to_string()));
    }

    #[test]
    fn rejects_env_value_with_nul() {
        let json = serde_json::json!({
            "kind": "binary",
            "tool": {"name": "hello", "argv_passthrough": true},
            "include": {"env": {"FOO": "a\u{0000}b"}},
            "platforms": {
                "linux_amd64": {"sha256": "4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c"}
            }
        })
        .to_string();
        let err = parse(&json).unwrap_err();
        assert_eq!(err, ManifestError::InvalidEnvValue("FOO".to_string()));
    }

    #[test]
    fn rejects_env_value_not_string() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "hello", "argv_passthrough": true},
            "include": {"env": {"FOO": 5}},
            "platforms": {
                "linux_amd64": {"sha256": "4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c"}
            }
        }"#;
        let err = parse(json).unwrap_err();
        assert!(matches!(err, ManifestError::InvalidJson(_)), "got {err:?}");
    }

    #[test]
    fn rejects_include_not_object() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "hello", "argv_passthrough": true},
            "include": "nope",
            "platforms": {
                "linux_amd64": {"sha256": "4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c"}
            }
        }"#;
        let err = parse(json).unwrap_err();
        assert!(matches!(err, ManifestError::InvalidJson(_)), "got {err:?}");
    }

    #[test]
    fn ignores_unknown_include_members() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "hello", "argv_passthrough": true},
            "include": {"env": {"FOO": "bar"}, "files": [{"path": "x"}]},
            "platforms": {
                "linux_amd64": {"sha256": "4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c3a4f9c"}
            }
        }"#;
        let m = parse(json).unwrap();
        assert_eq!(m.include.env.get("FOO").map(String::as_str), Some("bar"));
    }

    #[test]
    fn parses_pure_component_manifest() {
        let json = r#"{
            "kind": "binary",
            "methods": ["status", "diff"],
            "platforms": {
                "linux_amd64": {"sha256": "abababababababababababababababababababababababababababababababab"}
            }
        }"#;
        let m = parse(json).unwrap();
        assert_eq!(m.shape, ComponentShape::Component);
        assert!(m.tool.is_none());
        assert_eq!(m.methods.len(), 2);
    }

    #[test]
    fn parses_tool_external_manifest() {
        let json = r#"{
            "kind": "external",
            "tool": {"name": "rg", "argv_passthrough": true},
            "platforms": {
                "linux_amd64": {
                    "sha256": "ad3a44e3d8b8a9d39c1f7b4d1a9b9e3a5e7c2f6c8b4f3a1d2e9c8b7a6e5d4c3b",
                    "url": "https://github.com/BurntSushi/ripgrep/releases/download/14.1.1/ripgrep-14.1.1-x86_64-unknown-linux-musl.tar.gz",
                    "archive": "tar.gz",
                    "binary_in_archive": "ripgrep-14.1.1-x86_64-unknown-linux-musl/rg",
                    "archive_sha256": "4cf9f2741e6c465ffdb7c26f38056a59e2a2544b51f7cc128ef09337b3995f5f"
                }
            }
        }"#;
        let m = parse(json).unwrap();
        assert_eq!(m.kind, ManifestKind::External);
        assert_eq!(m.shape, ComponentShape::ToolExternal);
        let p = m.platforms.values().next().unwrap();
        assert!(matches!(p.archive, Archive::TarGz));
        assert_eq!(
            p.binary_in_archive.as_deref(),
            Some("ripgrep-14.1.1-x86_64-unknown-linux-musl/rg")
        );
        assert!(p.url.as_deref().unwrap().starts_with("https://"));
    }

    #[test]
    fn parses_external_bare_executable() {
        let json = r#"{
            "kind": "external",
            "tool": {"name": "jq", "argv_passthrough": true},
            "platforms": {
                "linux_amd64": {
                    "sha256": "5942c9b0934e510ee61eb3e30273f1b3fe2590df93933a93d7c58b81d19c8ff5",
                    "url": "https://github.com/jqlang/jq/releases/download/jq-1.7.1/jq-linux-amd64",
                    "archive": "none"
                }
            }
        }"#;
        let m = parse(json).unwrap();
        assert_eq!(m.shape, ComponentShape::ToolExternal);
        let p = m.platforms.values().next().unwrap();
        assert!(matches!(p.archive, Archive::None));
        assert!(p.binary_in_archive.is_none());
    }

    #[test]
    fn rejects_invalid_json() {
        let err = parse("{not json").unwrap_err();
        assert!(matches!(err, ManifestError::InvalidJson(_)));
    }

    #[test]
    fn rejects_missing_kind() {
        let json = r#"{"platforms": {}}"#;
        let err = parse(json).unwrap_err();
        assert_eq!(err, ManifestError::MissingKind);
    }

    #[test]
    fn rejects_unknown_kind() {
        let json = r#"{"kind": "magic", "platforms": {}}"#;
        let err = parse(json).unwrap_err();
        assert_eq!(err, ManifestError::UnknownKind("magic".to_string()));
    }

    #[test]
    fn rejects_external_without_tool() {
        let json = r#"{
            "kind": "external",
            "platforms": {
                "linux_amd64": {
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "url": "https://example.com/x",
                    "archive": "none"
                }
            }
        }"#;
        let err = parse(json).unwrap_err();
        assert_eq!(err, ManifestError::ExternalRequiresTool);
    }

    #[test]
    fn rejects_external_with_methods() {
        let json = r#"{
            "kind": "external",
            "tool": {"name": "x", "argv_passthrough": true},
            "methods": ["foo"],
            "platforms": {
                "linux_amd64": {
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "url": "https://example.com/x",
                    "archive": "none"
                }
            }
        }"#;
        let err = parse(json).unwrap_err();
        assert_eq!(err, ManifestError::ExternalCannotDeclareMethods);
    }

    #[test]
    fn rejects_binary_without_methods_or_tool() {
        let json = r#"{
            "kind": "binary",
            "platforms": {
                "linux_amd64": {"sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}
            }
        }"#;
        let err = parse(json).unwrap_err();
        assert_eq!(err, ManifestError::BinaryRequiresMethodsOrTool);
    }

    #[test]
    fn rejects_invalid_tool_name() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "1bad", "argv_passthrough": true},
            "platforms": {
                "linux_amd64": {"sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}
            }
        }"#;
        let err = parse(json).unwrap_err();
        let is_invalid = matches!(err, ManifestError::InvalidToolName(_));
        assert!(is_invalid, "got {err:?}");
    }

    #[test]
    fn rejects_http_url() {
        let json = r#"{
            "kind": "external",
            "tool": {"name": "x", "argv_passthrough": true},
            "platforms": {
                "linux_amd64": {
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "url": "http://example.com/x",
                    "archive": "none"
                }
            }
        }"#;
        let err = parse(json).unwrap_err();
        let is_url = matches!(err, ManifestError::InvalidUrl { .. });
        assert!(is_url, "got {err:?}");
    }

    #[test]
    fn rejects_file_url() {
        let json = r#"{
            "kind": "external",
            "tool": {"name": "x", "argv_passthrough": true},
            "platforms": {
                "linux_amd64": {
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "url": "file:///etc/passwd",
                    "archive": "none"
                }
            }
        }"#;
        let err = parse(json).unwrap_err();
        let is_url = matches!(err, ManifestError::InvalidUrl { .. });
        assert!(is_url, "got {err:?}");
    }

    #[test]
    fn rejects_binary_with_url_field() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "x", "argv_passthrough": true},
            "platforms": {
                "linux_amd64": {
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "url": "https://example.com/x"
                }
            }
        }"#;
        let err = parse(json).unwrap_err();
        assert_eq!(err, ManifestError::BinaryKindForbidsField("url"));
    }

    #[test]
    fn rejects_external_without_url() {
        let json = r#"{
            "kind": "external",
            "tool": {"name": "x", "argv_passthrough": true},
            "platforms": {
                "linux_amd64": {
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "archive": "none"
                }
            }
        }"#;
        let err = parse(json).unwrap_err();
        assert_eq!(err, ManifestError::ExternalKindRequires("url"));
    }

    #[test]
    fn rejects_archive_without_binary_in_archive() {
        let json = r#"{
            "kind": "external",
            "tool": {"name": "x", "argv_passthrough": true},
            "platforms": {
                "linux_amd64": {
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "url": "https://example.com/x.tar.gz",
                    "archive": "tar.gz"
                }
            }
        }"#;
        let err = parse(json).unwrap_err();
        assert_eq!(err, ManifestError::ArchiveRequiresBinaryInArchive);
    }

    #[test]
    fn rejects_unsupported_os() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "x", "argv_passthrough": true},
            "platforms": {
                "freebsd_amd64": {"sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}
            }
        }"#;
        let err = parse(json).unwrap_err();
        let is_os = matches!(err, ManifestError::UnsupportedOs(_));
        assert!(is_os, "got {err:?}");
    }

    #[test]
    fn rejects_unsupported_arch() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "x", "argv_passthrough": true},
            "platforms": {
                "linux_riscv64": {"sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}
            }
        }"#;
        let err = parse(json).unwrap_err();
        let is_arch = matches!(err, ManifestError::UnsupportedArch(_));
        assert!(is_arch, "got {err:?}");
    }

    #[test]
    fn rejects_unsupported_archive() {
        let json = r#"{
            "kind": "external",
            "tool": {"name": "x", "argv_passthrough": true},
            "platforms": {
                "linux_amd64": {
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "url": "https://example.com/x.rar",
                    "archive": "rar"
                }
            }
        }"#;
        let err = parse(json).unwrap_err();
        let is_arch = matches!(err, ManifestError::UnsupportedArchive(_));
        assert!(is_arch, "got {err:?}");
    }

    #[test]
    fn rejects_sha256_not_64_hex_chars() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "x", "argv_passthrough": true},
            "platforms": {
                "linux_amd64": {"sha256": "tooshort"}
            }
        }"#;
        let err = parse(json).unwrap_err();
        let is_sha = matches!(err, ManifestError::InvalidSha256(_));
        assert!(is_sha, "got {err:?}");
    }

    #[test]
    fn rejects_binary_in_archive_with_dotdot() {
        let json = r#"{
            "kind": "external",
            "tool": {"name": "x", "argv_passthrough": true},
            "platforms": {
                "linux_amd64": {
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "url": "https://example.com/x.tar.gz",
                    "archive": "tar.gz",
                    "binary_in_archive": "../etc/passwd"
                }
            }
        }"#;
        let err = parse(json).unwrap_err();
        let is_path = matches!(err, ManifestError::InvalidBinaryInArchive(_));
        assert!(is_path, "got {err:?}");
    }

    #[test]
    fn rejects_binary_in_archive_absolute_path() {
        let json = r#"{
            "kind": "external",
            "tool": {"name": "x", "argv_passthrough": true},
            "platforms": {
                "linux_amd64": {
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "url": "https://example.com/x.tar.gz",
                    "archive": "tar.gz",
                    "binary_in_archive": "/etc/passwd"
                }
            }
        }"#;
        let err = parse(json).unwrap_err();
        let is_path = matches!(err, ManifestError::InvalidBinaryInArchive(_));
        assert!(is_path, "got {err:?}");
    }

    #[test]
    fn rejects_argv_passthrough_false() {
        let json = r#"{
            "kind": "binary",
            "tool": {"name": "x", "argv_passthrough": false},
            "platforms": {
                "linux_amd64": {"sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}
            }
        }"#;
        let err = parse(json).unwrap_err();
        assert_eq!(err, ManifestError::InvalidArgvPassthrough);
    }
}
