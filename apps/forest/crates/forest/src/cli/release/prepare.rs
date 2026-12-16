use std::fmt::Display;
use std::sync::Arc;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

use crate::{
    component_cache::ComponentCacheState,
    contracts::{self, EnabledContracts},
    forest_context::ForestContextState,
    models::{ComponentReference, Dependencies, ProjectValue},
    services::{
        component_binary, component_deno, components::ComponentsServiceState,
        project::ProjectParserState, templates::TemplatesServiceState,
    },
    state::State,
};

#[derive(clap::Parser)]
pub struct PrepareCommand {
    /// Prepare a local-only OpenTofu root from an exact Git commit, without component hooks.
    #[arg(long, value_name = "FULL_SHA", conflicts_with = "overrides")]
    pub(super) native: Option<String>,

    /// Prepare just this native environment. By default, prepare every environment.
    #[arg(long, short = 'e', alias = "env", requires = "native")]
    pub(super) environment: Option<String>,

    /// Supply reviewed forest.cue and forest_override.tf for an unconverted restore commit.
    #[arg(long, value_name = "DIRECTORY", requires = "native")]
    pub(super) adoption: Option<std::path::PathBuf>,

    #[arg(skip)]
    pub(super) scope: Scope,

    /// Override a config value for this release, without editing forest.cue.
    ///
    /// Two targets, told apart by whether the path names a component:
    ///
    ///   --set org/component.key=value   a component's config
    ///     e.g. --set understory/service.image.tag=main-601f507
    ///     Nested keys use dots: --set kjuulh/service.env_vars.LOG_LEVEL=debug
    ///
    ///   --set config.key=value          the deployment config block
    ///     e.g. --set config.image_tag=main-601f507
    ///
    /// A component-rendered destination (`forest/terraform@1`) consumes
    /// component config. A `forest/generic@1` destination has no component and
    /// is handed the deployment `config` block directly, so that is what a
    /// release contributes to for one of those.
    ///
    /// Either way the use is the same: a value the project cannot know when it
    /// is written — an image tag CI has just pushed, where forest.cue carries
    /// `main` or nothing as the fallback for a render with no override.
    #[arg(long = "set", value_name = "KEY=VALUE")]
    pub overrides: Vec<String>,
}

mod native;

#[derive(Clone, Default)]
pub(super) enum Scope {
    #[default]
    Preview,
    Direct(String),
    Unbounded,
}

fn component_items(doc: &ProjectValue, deps: &Dependencies) -> anyhow::Result<Vec<DeploymentItem>> {
    let mut items = Vec::new();
    for component_ref in deps.get_components() {
        let Some(ProjectValue::Map(component)) = doc.get_from_component(&component_ref) else {
            continue;
        };
        if let Some(ProjectValue::Map(envs)) = component.get("env") {
            get_deployment_items(
                &mut items,
                Some(component_ref),
                component.get("config"),
                envs,
            )?;
        }
    }
    Ok(items)
}

impl Scope {
    fn accepts(&self, items: &[DeploymentItem]) -> bool {
        match self {
            Self::Preview => !items.is_empty(),
            Self::Direct(env) => items.iter().any(|item| &item.env == env),
            Self::Unbounded => false,
        }
    }
}

impl PrepareCommand {
    // Resolve project routes before registry access. A config-only deployment of a native
    // root would contain no Terraform. Never publish it, even alongside ordinary routes.
    pub(super) fn project_items(
        &self,
        doc: &ProjectValue,
        deps: &Dependencies,
    ) -> anyhow::Result<Vec<DeploymentItem>> {
        let mut items = Vec::new();
        if let ProjectValue::Map(keys) = doc
            && let Some(ProjectValue::Map(project)) = keys.get("project")
            && let Some(ProjectValue::Map(envs)) = project.get("env")
        {
            get_deployment_items(&mut items, None, project.get("config"), envs)?;
        }
        let count = items.len();
        let mut targets_native = false;
        items.retain(|item| {
            if !native::is_native(item) {
                return true;
            }
            targets_native |= matches!(&self.scope, Scope::Direct(env) if env == &item.env);
            false
        });
        if items.len() != count {
            // A component may be the only renderer for the requested environment.
            // Its version and config are resolved later, before invoking hooks.
            anyhow::ensure!(
                !targets_native
                    && !matches!(self.scope, Scope::Unbounded)
                    && (self.scope.accepts(&items)
                        || self.scope.accepts(&component_items(doc, deps)?)),
                "native OpenTofu is local only; use forest release prepare --native <FULL_SHA>"
            );
            tracing::warn!("omitting local-only native Terraform routes");
        }
        Ok(items)
    }

    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        if state.context().inherited() {
            anyhow::bail!("deploy prepare should never be called from a component");
        }

        match &self.native {
            Some(commit) => {
                native::prepare(
                    commit,
                    self.environment.as_deref(),
                    self.adoption.as_deref(),
                )
                .await
            }
            None => self.prepare_components(state).await,
        }
    }

    async fn prepare_components(&self, state: &State) -> anyhow::Result<()> {
        let parser = state.project_parser();
        let specs = parser.get_project_specs().await?;
        let project_items = self.project_items(&specs.other, &specs.dependencies)?;
        let mut project = parser.resolve_project(specs).await?;

        let (deployment_overrides, component_overrides): (Vec<&String>, Vec<&String>) = self
            .overrides
            .iter()
            .partition(|kv| kv.starts_with(DEPLOYMENT_CONFIG_PREFIX));

        for kv in component_overrides {
            apply_config_override(&mut project.other, kv)
                .with_context(|| format!("invalid --set value: {kv}"))?;
        }

        let enabled_contracts = EnabledContracts::from_project_dependencies(&project);
        enabled_contracts.require(contracts::CONTRACT_DEPLOYMENT)?;

        tracing::info!("enabled contracts: {}", enabled_contracts);

        state
            .components_service()
            .get_components_project(project.clone())
            .await
            .context("auto-resolving project dependencies")?;

        let mut deployment_items = component_items(&project.other, &project.dependencies)?;
        deployment_items.extend(project_items);

        for item in &mut deployment_items {
            for kv in &deployment_overrides {
                apply_deployment_config_override(item, kv)
                    .with_context(|| format!("invalid --set value: {kv}"))?;
            }
        }

        tracing::info!("generate deployment env");

        let deployment_output = project.path.join(".forest").join("deployment");
        if deployment_output.exists() {
            tokio::fs::remove_dir_all(&deployment_output).await?;
        }

        tokio::fs::create_dir_all(&deployment_output)
            .await
            .context("create deployment preparation output")?;

        let call_resolver = {
            let mut component_map: std::collections::HashMap<String, (std::path::PathBuf, String)> =
                std::collections::HashMap::new();
            for dep in project.dependencies.get_components() {
                let component_id = format!("{}/{}", dep.organisation, dep.name);
                match &dep.source {
                    crate::models::ComponentSource::Local(path) => {
                        if component_deno::is_deno_component(path) {
                            if let Some(entrypoint) = component_deno::resolve_entrypoint(path) {
                                component_map.insert(component_id, (path.clone(), entrypoint));
                            }
                        }
                    }
                    crate::models::ComponentSource::Versioned(version) => {
                        let Some(cache_dir) = dirs::cache_dir() else {
                            continue;
                        };
                        let dep_path = cache_dir
                            .join("forest")
                            .join("components")
                            .join(&dep.organisation)
                            .join(&dep.name)
                            .join(version.to_string());
                        if component_deno::is_deno_component_with_meta(
                            &dep_path,
                            Some(&dep.organisation),
                            Some(&dep.name),
                            Some(&version.to_string()),
                        ) {
                            if let Some(entrypoint) = component_deno::resolve_entrypoint_with_meta(
                                &dep_path,
                                Some(&dep.organisation),
                                Some(&dep.name),
                                Some(&version.to_string()),
                            ) {
                                component_map.insert(component_id, (dep_path, entrypoint));
                            }
                        }
                    }
                }
            }
            let component_map = Arc::new(component_map);
            let project_path = project.path.clone();
            let project_name = project.name.clone();
            let project_org = project.organisation.clone();

            let resolver: component_deno::ComponentCallResolver =
                Box::new(move |component_id, method, spec, input, call_context| {
                    let component_map = Arc::clone(&component_map);
                    let project_path = project_path.clone();
                    let project_name = project_name.clone();
                    let project_org = project_org.clone();

                    Box::pin(async move {
                        let (component_dir, entrypoint) = component_map
                            .get(&component_id)
                            .ok_or_else(|| anyhow::anyhow!("unknown component: {component_id}"))?;

                        let ctx = match call_context {
                            Some(mut ctx) => {
                                ctx.project = ctx.project.or(Some(project_name));
                                ctx.organisation = ctx.organisation.or(project_org);
                                ctx.work_dir = ctx
                                    .work_dir
                                    .or(Some(project_path.to_string_lossy().to_string()));
                                ctx
                            }
                            None => forest_sdk::CallContext {
                                project: Some(project_name),
                                organisation: project_org,
                                work_dir: Some(project_path.to_string_lossy().to_string()),
                                ..Default::default()
                            },
                        };

                        component_deno::invoke_deno_component(
                            component_dir,
                            entrypoint,
                            &method,
                            &spec,
                            &input,
                            Some(&ctx),
                            None,
                        )
                        .await
                    })
                });
            resolver
        };

        for deployment_item in deployment_items {
            tracing::info!(
                env = deployment_item.env,
                destination = deployment_item.destination,
                destination_type = deployment_item.destination_type,
                component = deployment_item.component.as_ref().map(|c| c.to_string()),
                "prepare deployment item",
            );

            let output_path = deployment_output
                .join(&deployment_item.env)
                .join(&deployment_item.destination)
                .join(&deployment_item.destination_type);

            let Some(component) = &deployment_item.component else {
                tracing::info!(
                    env = deployment_item.env,
                    destination = deployment_item.destination,
                    "no component for this deployment item — writing config only",
                );

                write_forest_config(&output_path, &deployment_item).await?;
                continue;
            };

            let component_path = match &component.source {
                crate::models::ComponentSource::Local(path) => path.clone(),
                crate::models::ComponentSource::Versioned(version) => {
                    let cache_dir = state
                        .component_cache()
                        .versioned_component_dir(&component.organisation, &component.name, version)
                        .await?;
                    if !cache_dir.exists() {
                        anyhow::bail!(
                            "component {}/{}@{} is not in the cache; run `forest deps` to download it first",
                            component.organisation,
                            component.name,
                            version,
                        );
                    }
                    cache_dir
                }
            };
            let component_path = &component_path;

            tokio::fs::create_dir_all(&output_path)
                .await
                .context("create output dir")?;

            let template_dir = component_path
                .join("templates")
                .join("deployment")
                .join(&deployment_item.destination_type);

            if template_dir.exists() {
                let template_config = if let Some(ref bp) =
                    component_binary::resolve_binary(component_path, &component.name)
                {
                    component_binary::get_template_config(bp)
                        .await
                        .unwrap_or_default()
                } else {
                    forest_sdk::TemplateConfig::default()
                };

                tracing::info!(
                    "rendering templates from {} for {}/{}{}",
                    template_dir.display(),
                    deployment_item.env,
                    deployment_item.destination,
                    if !template_config.skip.is_empty() {
                        format!(" (skipping: {:?})", template_config.skip)
                    } else {
                        String::new()
                    },
                );

                state
                    .templates_service()
                    .template_folder(
                        &template_dir,
                        &output_path,
                        &deployment_item.config.as_ref(),
                        &[("env", &deployment_item.env)],
                    )
                    .await
                    .context("render deployment templates")?;

                for pattern in &template_config.skip {
                    let glob_pattern = output_path.join(pattern).to_string_lossy().to_string();
                    for entry in glob::glob(&glob_pattern).into_iter().flatten().flatten() {
                        if entry.is_file() {
                            let _ = tokio::fs::remove_file(&entry).await;
                            tracing::debug!("skipped: {}", entry.display());
                        }
                    }
                }
            }

            let hook_result = {
                let spec_json = deployment_item
                    .config
                    .as_ref()
                    .map(|c| serde_json::to_value(c).unwrap_or_default())
                    .unwrap_or(serde_json::Value::Object(serde_json::Map::new()));
                let empty_input = serde_json::Value::Object(serde_json::Map::new());
                let call_context = forest_sdk::CallContext {
                    project: Some(project.name.clone()),
                    organisation: project.organisation.clone(),
                    environment: Some(deployment_item.env.clone()),
                    work_dir: Some(project.path.to_string_lossy().to_string()),
                    ..Default::default()
                };

                if let Some(binary_path) =
                    component_binary::resolve_binary(component_path, &component.name)
                {
                    tracing::info!(
                        "invoking deployment prepare hook on {}/{}",
                        component.organisation,
                        component.name
                    );
                    Some(
                        component_binary::invoke_component_with_context(
                            &binary_path,
                            "hooks/forest/deployment/prepare",
                            &spec_json,
                            &empty_input,
                            Some(&call_context),
                        )
                        .await
                        .with_context(|| {
                            format!(
                                "deployment prepare hook failed for {}/{}",
                                component.organisation, component.name
                            )
                        })?,
                    )
                } else if crate::services::component_deno::is_deno_component(component_path) {
                    if let Some(entrypoint) =
                        crate::services::component_deno::resolve_entrypoint(component_path)
                    {
                        tracing::info!(
                            "invoking deno deployment prepare hook on {}/{}",
                            component.organisation,
                            component.name
                        );
                        Some(
                            crate::services::component_deno::invoke_deno_component(
                                component_path,
                                &entrypoint,
                                "hooks/forest/deployment/prepare",
                                &spec_json,
                                &empty_input,
                                Some(&call_context),
                                Some(&call_resolver),
                            )
                            .await
                            .with_context(|| {
                                format!(
                                    "deno deployment prepare hook failed for {}/{}",
                                    component.organisation, component.name
                                )
                            })?,
                        )
                    } else {
                        None
                    }
                } else {
                    None
                }
            };

            if let Some(result) = hook_result {
                if let Some(manifests) = result.get("manifests").and_then(|v| v.as_array()) {
                    for manifest in manifests {
                        let obj = manifest
                            .as_object()
                            .context("manifest must be an object with name and content")?;
                        let name = obj
                            .get("name")
                            .and_then(|n| n.as_str())
                            .context("manifest.name is required")?;
                        let content = obj
                            .get("content")
                            .and_then(|c| c.as_str())
                            .context("manifest.content is required")?;

                        let file_path = output_path.join(name);
                        tokio::fs::write(&file_path, content)
                            .await
                            .with_context(|| format!("write manifest {name}"))?;
                        tracing::info!("wrote manifest: {}", file_path.display());
                    }
                }
            }

            write_forest_config(&output_path, &deployment_item).await?;

            tracing::info!("generated deployment at: {}", output_path.display());
        }

        Ok(())
    }
}

async fn write_forest_config(
    output_path: &std::path::Path,
    deployment_item: &DeploymentItem,
) -> anyhow::Result<()> {
    let config_file_path = output_path.join("forest").join("config.json");
    if let Some(parent) = config_file_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .context("forest config file path")?;
    }

    let mut config_file = tokio::fs::File::create(config_file_path)
        .await
        .context("create config file")?;
    config_file
        .write_all(
            serde_json::to_string_pretty(deployment_item)
                .context("serialize deployment item")?
                .as_bytes(),
        )
        .await
        .context("write forest config")?;
    config_file.flush().await?;

    Ok(())
}

fn get_deployment_items(
    deployment_items: &mut Vec<DeploymentItem>,
    component_ref: Option<ComponentReference>,
    config: Option<&ProjectValue>,
    envs: &std::collections::HashMap<String, ProjectValue>,
) -> anyhow::Result<()> {
    for (env, value) in envs {
        let ProjectValue::Map(env_config) = value else {
            tracing::trace!("env is required to be a map");
            continue;
        };

        let Some(ProjectValue::Array(destinations)) = env_config.get("destinations") else {
            tracing::trace!("destinations key is required for env config");
            continue;
        };

        let config_values = env_config.get("config");

        let config = match (config, config_values) {
            (None, None) => None,
            (None, Some(config)) => Some(config.clone()),
            (Some(config), None) => Some(config.clone()),
            (Some(base_config), Some(patch_config)) => {
                let config = merge_config(base_config.clone(), patch_config.clone());

                Some(config)
            }
        };

        for destination in destinations {
            let ProjectValue::Map(destination_config) = destination else {
                anyhow::bail!("destination is required to be a map");
            };

            let Some(ProjectValue::String(dest)) = destination_config.get("destination") else {
                anyhow::bail!("item is required to have a destination");
            };

            let Some(ProjectValue::String(destination_type)) = destination_config.get("type")
            else {
                anyhow::bail!("destination is required to have a type");
            };

            deployment_items.push(DeploymentItem {
                env: env.clone(),
                destination: dest.clone(),
                destination_type: destination_type.clone(),
                component: component_ref.clone(),
                config: config.clone(),
            })
        }
    }

    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploymentItem {
    env: String,
    destination: String,
    destination_type: String,
    component: Option<ComponentReference>,
    config: Option<ProjectValue>,
}

impl Display for DeploymentItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.component {
            Some(component) => {
                write!(
                    f,
                    "{}/{}/{} (component={})",
                    self.env, self.destination, self.destination_type, component
                )
            }
            None => {
                write!(
                    f,
                    "{}/{}/{}",
                    self.env, self.destination, self.destination_type
                )
            }
        }
    }
}

fn merge_config(base: ProjectValue, patch: ProjectValue) -> ProjectValue {
    match (base, patch) {
        (ProjectValue::String(_base), ProjectValue::String(patch)) => ProjectValue::String(patch),
        (ProjectValue::Integer(_base), ProjectValue::Integer(patch)) => {
            ProjectValue::Integer(patch)
        }
        (ProjectValue::Decimal(_base), ProjectValue::Decimal(patch)) => {
            ProjectValue::Decimal(patch)
        }
        (ProjectValue::Bool(_base), ProjectValue::Bool(patch)) => ProjectValue::Bool(patch),
        (ProjectValue::Map(base), ProjectValue::Map(patch)) => {
            let mut base = base.clone();

            for (patch_key, patch_val) in patch {
                match base.get_mut(&patch_key) {
                    Some(base_value) => {
                        let patch_val = merge_config(base_value.clone(), patch_val);
                        base.insert(patch_key, patch_val);
                    }
                    None => {
                        base.insert(patch_key, patch_val);
                    }
                }
            }

            ProjectValue::Map(base)
        }
        (ProjectValue::Array(base), ProjectValue::Array(patch)) => {
            let mut base = base.clone();

            for p in patch {
                base.push(p);
            }

            ProjectValue::Array(base)
        }
        (_, value) => value,
    }
}

const DEPLOYMENT_CONFIG_PREFIX: &str = "config.";

fn apply_deployment_config_override(item: &mut DeploymentItem, kv: &str) -> anyhow::Result<()> {
    let (path, value) = kv
        .split_once('=')
        .ok_or_else(|| anyhow::anyhow!("expected config.KEY=VALUE format"))?;

    let key = path
        .strip_prefix(DEPLOYMENT_CONFIG_PREFIX)
        .ok_or_else(|| anyhow::anyhow!("expected config.KEY=VALUE format, got: {path}"))?;

    if key.is_empty() {
        anyhow::bail!("expected config.KEY=VALUE format, got an empty key");
    }
    if key.contains('.') {
        anyhow::bail!(
            "'{key}' is nested, and a destination receives this block flattened to a string \
             map — a nested key would be dropped before the provider saw it. Use a flat key."
        );
    }

    let config = item
        .config
        .get_or_insert_with(|| ProjectValue::Map(Default::default()));
    let ProjectValue::Map(config) = config else {
        anyhow::bail!("deployment config for '{}' is not a map", item.destination);
    };

    config.insert(key.to_string(), ProjectValue::String(value.to_string()));
    Ok(())
}

fn apply_config_override(root: &mut ProjectValue, kv: &str) -> anyhow::Result<()> {
    let (path, value) = kv
        .split_once('=')
        .ok_or_else(|| anyhow::anyhow!("expected KEY=VALUE format"))?;

    let (component_part, config_path) = path
        .split_once('.')
        .ok_or_else(|| anyhow::anyhow!("expected org/component.key format, got: {path}"))?;

    let (org, name) = component_part
        .split_once('/')
        .ok_or_else(|| anyhow::anyhow!("expected org/component, got: {component_part}"))?;

    let ProjectValue::Map(root_map) = root else {
        anyhow::bail!("project config root is not a map");
    };

    let org_map = root_map
        .entry(org.to_string())
        .or_insert_with(|| ProjectValue::Map(Default::default()));
    let ProjectValue::Map(org_map) = org_map else {
        anyhow::bail!("organisation '{org}' config is not a map");
    };

    let comp_map = org_map
        .entry(name.to_string())
        .or_insert_with(|| ProjectValue::Map(Default::default()));
    let ProjectValue::Map(comp_map) = comp_map else {
        anyhow::bail!("component '{org}/{name}' config is not a map");
    };

    let config_map = comp_map
        .entry("config".to_string())
        .or_insert_with(|| ProjectValue::Map(Default::default()));
    let ProjectValue::Map(config_map) = config_map else {
        anyhow::bail!("component '{org}/{name}' config block is not a map");
    };

    let keys: Vec<&str> = config_path.split('.').collect();
    let mut current = config_map;

    for key in &keys[..keys.len() - 1] {
        let entry = current
            .entry(key.to_string())
            .or_insert_with(|| ProjectValue::Map(Default::default()));
        let ProjectValue::Map(next) = entry else {
            anyhow::bail!("config key '{key}' is not a map");
        };
        current = next;
    }

    let final_key = keys.last().unwrap().to_string();
    current.insert(final_key, ProjectValue::String(value.to_string()));

    Ok(())
}

#[cfg(test)]
mod deployment_config_override_tests {
    use super::*;

    fn item() -> DeploymentItem {
        DeploymentItem {
            env: "data".into(),
            destination: "^data-prod/.*$".into(),
            destination_type: "forest/generic@1".into(),
            component: None,
            config: None,
        }
    }

    fn get(item: &DeploymentItem, key: &str) -> Option<String> {
        let Some(ProjectValue::Map(config)) = item.config.as_ref() else {
            return None;
        };
        match config.get(key) {
            Some(ProjectValue::String(s)) => Some(s.clone()),
            _ => None,
        }
    }

    #[test]
    fn sets_a_key_on_an_item_that_had_no_config_at_all() {
        let mut i = item();
        apply_deployment_config_override(&mut i, "config.image_tag=main-601f507").unwrap();
        assert_eq!(get(&i, "image_tag").as_deref(), Some("main-601f507"));
    }

    #[test]
    fn replaces_the_fallback_the_project_declared() {
        let mut i = item();
        apply_deployment_config_override(&mut i, "config.image_tag=main").unwrap();
        apply_deployment_config_override(&mut i, "config.image_tag=main-601f507").unwrap();
        assert_eq!(get(&i, "image_tag").as_deref(), Some("main-601f507"));
    }

    #[test]
    fn leaves_the_projects_other_keys_alone() {
        let mut i = item();
        apply_deployment_config_override(&mut i, "config.service=canopy_connect").unwrap();
        apply_deployment_config_override(&mut i, "config.image_tag=main-601f507").unwrap();
        assert_eq!(get(&i, "service").as_deref(), Some("canopy_connect"));
        assert_eq!(get(&i, "image_tag").as_deref(), Some("main-601f507"));
    }

    #[test]
    fn a_value_may_contain_equals_signs() {
        let mut i = item();
        apply_deployment_config_override(&mut i, "config.args=--flag=1").unwrap();
        assert_eq!(get(&i, "args").as_deref(), Some("--flag=1"));
    }

    #[test]
    fn an_empty_value_is_allowed_because_clearing_a_key_is_meaningful() {
        let mut i = item();
        apply_deployment_config_override(&mut i, "config.image_tag=").unwrap();
        assert_eq!(get(&i, "image_tag").as_deref(), Some(""));
    }

    #[test]
    fn the_prefix_is_what_routes_a_set_to_one_target_or_the_other() {
        let component = "understory/service.image.tag=main-601f507";
        let deployment = "config.image_tag=main-601f507";

        assert!(!component.starts_with(DEPLOYMENT_CONFIG_PREFIX));
        assert!(deployment.starts_with(DEPLOYMENT_CONFIG_PREFIX));

        assert!(apply_deployment_config_override(&mut item(), component).is_err());
        apply_deployment_config_override(&mut item(), deployment).unwrap();
    }

    #[test]
    fn rejects_a_nested_key_rather_than_dropping_it_silently() {
        let err = apply_deployment_config_override(&mut item(), "config.image.tag=main-601f507")
            .unwrap_err()
            .to_string();
        assert!(err.contains("nested"), "got: {err}");
    }

    #[test]
    fn rejects_input_that_is_not_key_equals_value() {
        for bad in ["config.image_tag", "", "image_tag=x"] {
            assert!(
                apply_deployment_config_override(&mut item(), bad).is_err(),
                "'{bad}' should not parse"
            );
        }
        let err = apply_deployment_config_override(&mut item(), "config.=main-601f507")
            .unwrap_err()
            .to_string();
        assert!(err.contains("empty key"), "got: {err}");
    }
}
