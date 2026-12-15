use std::{collections::BTreeMap, fs, path::Path};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{DeploymentItem, ProjectValue, get_deployment_items, write_forest_config};

mod adoption;
mod backend;
mod source;

const CUE: &str = "forest.cue";
const OVERRIDE: &str = "forest_override.tf";

pub(super) fn is_native(item: &DeploymentItem) -> bool {
    if item.destination_type != "forest/terraform@1" {
        return false;
    }
    let Some(ProjectValue::Map(config)) = &item.config else {
        return false;
    };
    matches!(config.get("terraform"), Some(ProjectValue::Map(tf)) if tf.contains_key("root"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    root: String,
    #[serde(default)]
    include: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
}

fn slug(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn routing(doc: &Value, environment: Option<&str>) -> Result<(DeploymentItem, Config)> {
    let project = &doc["project"];
    ensure!(
        doc.as_object().is_some_and(|o| o.len() == 2)
            && doc["dependencies"]
                .as_object()
                .is_some_and(|d| d.len() == 1)
            && doc["dependencies"]["forest/deployment"]["version"]
                .as_str()
                .is_some_and(|v| semver::Version::parse(v).is_ok()),
        "native roots require only project and a pinned forest/deployment dependency; no component overlays"
    );
    ensure!(
        project["organisation"].as_str().is_some_and(slug)
            && project["name"].as_str().is_some_and(slug)
            && project.get("config").is_none(),
        "set project.name, project.organisation and only environment-local configuration"
    );
    let envs = serde_json::from_value(project["env"].clone()).context("expected project.env")?;
    let mut items = Vec::new();
    get_deployment_items(&mut items, None, None, &envs)?;
    let mut routes = BTreeMap::new();
    let mut destinations = std::collections::BTreeSet::new();
    for item in items {
        ensure!(
            destinations.insert(item.destination.clone()),
            "native environments cannot share a destination"
        );
        let name = item.env.clone();
        ensure!(
            routes.insert(name, route(item)?).is_none(),
            "expected one destination per native environment"
        );
    }
    ensure!(
        !routes.is_empty() && routes.len() == envs.len(),
        "every native environment requires a destination"
    );
    match environment {
        Some(name) => routes.remove(name).context("unknown native environment"),
        None if routes.len() == 1 => Ok(routes.pop_first().unwrap().1),
        None => anyhow::bail!("multiple native environments: select one with --environment"),
    }
}

fn route(mut item: DeploymentItem) -> Result<(DeploymentItem, Config)> {
    ensure!(
        item.destination_type == "forest/terraform@1"
            && slug(&item.env)
            && item
                .destination
                .strip_prefix('^')
                .and_then(|v| v.strip_suffix('$'))
                .is_some_and(slug),
        "expected a named environment and an exact ^destination$ of type forest/terraform@1"
    );
    let Some(ProjectValue::Map(mut config)) = item.config.take() else {
        anyhow::bail!("expected config.terraform.root")
    };
    ensure!(
        config.len() == 1,
        "native inputs belong to the environment, not the source config"
    );
    let terraform = config
        .remove("terraform")
        .context("expected config.terraform")?;
    let config: Config = serde_json::from_value(serde_json::to_value(terraform)?)?;
    ensure!(
        config.root == ".",
        "only config.terraform.root = . is supported"
    );
    Ok((item, config))
}

// Git paths are bytewise. An excluded directory must not alias a staged one.
fn require_distinct_paths(stage: &Path) -> Result<()> {
    let probe = stage.join("test-é");
    fs::File::create_new(&probe)?;
    ensure!(
        !stage.join("TEST-é").try_exists()? && !stage.join("test-e\u{301}").try_exists()?,
        "use a case- and normalization-sensitive filesystem for TMPDIR"
    );
    fs::remove_file(probe)?;
    Ok(())
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn stage_file(
    root: &Path,
    backends: &mut backend::Backends,
    path: &str,
    bytes: &[u8],
) -> Result<Value> {
    if !forest_manifest::native_asset::zip_path(path) {
        let text =
            std::str::from_utf8(bytes).with_context(|| format!("non-UTF-8 source: {path}"))?;
        ensure!(!text.contains('\0'), "binary data in {path}");
        backends
            .inspect(path, text)
            .with_context(|| format!("checking {path}"))?;
    }
    let destination = root.join(path);
    fs::create_dir_all(destination.parent().unwrap())?;
    fs::File::create_new(destination)
        .and_then(|mut file| std::io::Write::write_all(&mut file, bytes))?;
    Ok(json!({"size": bytes.len(), "sha256": digest(bytes)}))
}

pub(super) async fn prepare(
    commit: &str,
    environment: Option<&str>,
    adoption: Option<&Path>,
) -> Result<()> {
    let tree = source::Tree::read(commit)?;
    let stage = tempfile::Builder::new()
        .prefix("forest-native-")
        .tempdir()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700))?;
    }
    require_distinct_paths(stage.path())?;
    let (cue, overlay) = match adoption {
        Some(dir) => {
            ensure!(
                !tree.has(CUE) && !tree.has(OVERRIDE),
                "adoption would replace an existing Forest project or override"
            );
            let (cue, overlay) = adoption::read_pair(dir)?;
            (cue, Some(overlay))
        }
        None => (tree.read_cue()?, None),
    };
    fs::write(stage.path().join(CUE), &cue)?;
    let output = crate::tools::cue::output(|| {
        let mut cmd = tokio::process::Command::new("cue");
        cmd.current_dir(stage.path())
            .env("CUE_REGISTRY", "none")
            .args(["export", "./forest.cue", "--out", "json"]);
        cmd
    })
    .await?;
    ensure!(
        output.status.success(),
        "cannot export standalone forest.cue with the registry disabled"
    );
    let doc: Value = serde_json::from_slice(&output.stdout)?;
    let (item, config) = routing(&doc, environment)?;
    let relative = format!(
        "deployment/{}/{}/{}",
        item.env, item.destination, item.destination_type
    );
    let root = stage.path().join(&relative);
    let mut files = BTreeMap::new();
    let mut backends = backend::Backends::default();
    let mut write = |path: &str, bytes: &[u8]| -> Result<()> {
        let pin = stage_file(&root, &mut backends, path, bytes)?;
        files.insert(path.to_owned(), pin);
        Ok(())
    };
    tree.stage(&config, adoption.is_some(), &mut write)?;
    if let Some(text) = overlay {
        write(OVERRIDE, text.as_bytes())?;
    }
    backends.require_http()?;
    write_forest_config(&root, &item).await?;
    let manifest = json!({
        "commit": commit, "adoption": adoption.is_some(), "project": doc["project"]["name"],
        "organisation": doc["project"]["organisation"], "deployment": item, "root": relative,
        "cue_sha256": digest(&cue), "files": files, "import_files": backends.import_files,
        "exclude": config.exclude,
        "config_sha256": digest(fs::read(root.join("forest/config.json"))?),
    });
    fs::write(
        stage.path().join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    eprintln!(
        "Local source only: {} files. No plan, upload or apply. Remove the directory after review.",
        files.len()
    );
    if !backends.import_files.is_empty() {
        eprintln!(
            "Review historical imports listed under import_files in manifest.json before planning."
        );
    }
    println!("{}", stage.keep().display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_zip_preserves_binary_source_and_pins_the_original_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let mut backends = backend::Backends::default();
        let data = b"PK\x03\x04\0\xff\r\nbackend \"local\" {}";
        for path in ["main.tf", "asset.sh", "asset.bin"] {
            assert!(stage_file(dir.path(), &mut backends, path, data).is_err());
            assert!(stage_file(dir.path(), &mut backends, path, b"abc\0").is_err());
        }
        let path = "data/collector.zip";
        let pin = stage_file(dir.path(), &mut backends, path, data).unwrap();
        assert_eq!(fs::read(dir.path().join(path)).unwrap(), data);
        assert_eq!(pin["size"], data.len());
        assert_eq!(pin["sha256"], hex::encode(Sha256::digest(data)));
        assert!(backends.import_files.is_empty());
    }

    #[test]
    fn local_root_uses_one_exact_destination_without_publishing_source_settings() {
        let mut doc = json!({"project":{"organisation":"org","name":"infra","env":{"dev":{
            "config":{"terraform":{"root":"."}}, "destinations":[{"type":"forest/terraform@1","destination":"^core-dev$"}]
        }}},"dependencies":{"forest/deployment":{"version":"0.3.0"}}});
        doc["project"]["env"]["dev"]["config"]["terraform"]["exclude"] = json!(["other/dev"]);
        let (item, config) = routing(&doc, None).unwrap();
        assert!(item.config.is_none());
        assert_eq!(config.exclude, ["other/dev"]);
        for selector in ["^.*$", "core-dev", "^dev/prod$", "^dev|prod$"] {
            doc["project"]["env"]["dev"]["destinations"][0]["destination"] = json!(selector);
            assert!(routing(&doc, None).is_err());
        }
    }

    #[test]
    fn shared_roots_require_one_explicit_route_and_keep_its_own_file_policy() {
        let env = |name: &str| {
            json!({
                "config":{"terraform":{"root":".","include":[format!("{name}.sh")]}},
                "destinations":[{"type":"forest/terraform@1","destination":format!("^{name}$")}]
            })
        };
        let mut doc = json!({
            "project":{"organisation":"org","name":"infra","env":{
                "data-dev":env("data-dev"), "data":env("data-prod")
            }},
            "dependencies":{"forest/deployment":{"version":"0.3.0"}}
        });
        for invalid in [None, Some("data-prod"), Some(""), Some(".*")] {
            assert!(routing(&doc, invalid).is_err());
        }
        for (name, destination) in [("data-dev", "data-dev"), ("data", "data-prod")] {
            let (item, config) = routing(&doc, Some(name)).unwrap();
            assert_eq!(item.env, name);
            assert_eq!(item.destination, format!("^{destination}$"));
            assert_eq!(config.include, [format!("{destination}.sh")]);
        }
        let mut sibling = env("data-dev");
        for invalid in [sibling.clone(), json!({}), env(".*")] {
            doc["project"]["env"]["data"] = invalid;
            assert!(routing(&doc, Some("data-dev")).is_err());
        }
        sibling["destinations"] = json!([env("a")["destinations"][0], env("b")["destinations"][0]]);
        doc["project"]["env"]["data"] = sibling;
        assert!(routing(&doc, Some("data-dev")).is_err());
    }
}
