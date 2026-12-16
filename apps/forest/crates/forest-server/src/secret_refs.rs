use std::{collections::HashMap, sync::Arc};

use forest_models::{Destination, SecretReference, secret_policy::SecretUse};
use zeroize::Zeroizing;

use crate::{
    destinations::logger::DestinationLogger,
    secrets::{SecretError, SecretStore},
};

mod terraform {
    use std::{
        borrow::Cow,
        collections::{BTreeMap, HashSet},
        path::Path,
    };

    use anyhow::Context;
    use forest_infrastructure::ports::terraform::{
        github_modules, private_input_names, require_sensitive_inputs,
    };

    use super::{
        Arc, HashMap, Masks, Resolved, SecretReference, SecretStore, Zeroizing, resolve_error,
    };

    const PLAN: PhaseKeys = PhaseKeys {
        aws: "forest_plan_secret",
        providers: "forest_plan_provider_env",
        roles: "forest_plan_role_arns",
        role: "aws_plan_role_arn",
        inputs: "forest_plan_private_inputs_secret",
    };
    const APPLY: PhaseKeys = PhaseKeys {
        aws: "forest_apply_secret",
        providers: "forest_apply_provider_env",
        roles: "forest_apply_role_arns",
        role: "aws_apply_role_arn",
        inputs: "forest_apply_private_inputs_secret",
    };

    const PREVIEW_INPUTS: &str = "forest_preview_private_inputs_secret";
    const PREVIEW_PROVIDERS: &str = "forest_preview_provider_env";
    pub(crate) const GITHUB_MODULES: &str = "forest_github_modules_secret";

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum TerraformPhase {
        Plan,
        Apply,
        Preview,
    }

    struct PhaseKeys {
        aws: &'static str,
        providers: &'static str,
        roles: &'static str,
        role: &'static str,
        inputs: &'static str,
    }

    type ProviderRefs = Vec<(String, SecretReference)>;

    #[derive(Default)]
    struct ProviderEnv {
        refs: ProviderRefs,
        settings: Vec<(String, String)>,
    }

    struct PreviewRefs {
        inputs: Option<SecretReference>,
        providers: Option<ProviderEnv>,
    }

    struct PhaseRefs<'a> {
        keys: &'a PhaseKeys,
        aws: Option<SecretReference>,
        providers: ProviderRefs,
        settings: Vec<(String, String)>,
        role: Option<(&'static str, &'a str)>,
        inputs: Option<SecretReference>,
    }

    impl PhaseRefs<'_> {
        fn refs(&self) -> impl Iterator<Item = &SecretReference> {
            self.aws
                .iter()
                .chain(self.inputs.iter())
                .chain(self.providers.iter().map(|(_, r)| r))
        }
    }

    pub(crate) fn phase_metadata_key(key: &str) -> bool {
        matches!(key, PREVIEW_INPUTS | PREVIEW_PROVIDERS | GITHUB_MODULES)
            || [&PLAN, &APPLY].iter().any(|phase| {
                key == phase.aws
                    || key == phase.providers
                    || key == phase.roles
                    || key == phase.role
                    || key == phase.inputs
            })
    }

    pub(crate) fn has_phase_credentials(metadata: &HashMap<String, String>) -> bool {
        metadata.contains_key(PREVIEW_INPUTS)
            || metadata.contains_key(PREVIEW_PROVIDERS)
            || [&PLAN, &APPLY].iter().any(|phase| {
                [phase.aws, phase.providers, phase.roles, phase.inputs]
                    .iter()
                    .any(|key| metadata.contains_key(*key))
            })
    }

    fn account_id(value: &str) -> bool {
        value.len() == 12 && value.bytes().all(|byte| byte.is_ascii_digit())
    }

    fn iam_role_arn(arn: &str) -> bool {
        let mut parts = arn.splitn(6, ':');
        let (Some("arn"), Some(partition), Some("iam"), Some(""), Some(account), Some(resource)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return false;
        };
        (partition == "aws"
            || partition.strip_prefix("aws-").is_some_and(|suffix| {
                !suffix.is_empty()
                    && suffix
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            }))
            && account_id(account)
            && resource.strip_prefix("role/").is_some_and(|path| {
                let name = path.rsplit('/').next().unwrap_or_default();
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_+=,.@-".contains(&b))
                    && path.bytes().all(|b| b.is_ascii_graphic())
            })
    }

    fn phase_ref(
        organisation: &str,
        key: &str,
        value: &str,
        allow_field: bool,
    ) -> Result<SecretReference, String> {
        SecretReference::parse(value)
            .and_then(Result::ok)
            .filter(|r| (allow_field || r.key.is_none()) && r.organisation == organisation)
            .ok_or_else(|| {
                let whole = if allow_field { "" } else { "whole " };
                format!(
                    "metadata key '{key}' requires a {whole}same-organisation secret:// reference"
                )
            })
    }

    fn string_map(key: &str, value: &str) -> Result<BTreeMap<String, String>, String> {
        serde_json::from_str(value)
            .map_err(|_| format!("metadata key '{key}' must be a JSON object with string values"))
    }

    fn provider_env_name(key: &str, name: &str) -> Result<(), String> {
        use forest_domain::provider_env::{Refused, validate_name};
        validate_name(name).map_err(|refused| match refused {
            Refused::Invalid => format!("metadata key '{key}' has a name that {refused}"),
            Refused::Reserved => format!("metadata key '{key}': '{name}' {refused}"),
        })
    }

    fn credential_name(name: &str) -> bool {
        const KEY_MATERIAL: &[&str] = &[
            "AUTH",
            "BEARER",
            "CERT",
            "CERTIFICATE",
            "CONNECTION",
            "COOKIE",
            "DSN",
            "JWT",
            "P12",
            "PEM",
            "PFX",
            "PKCS12",
            "PRIVATE",
            "SAS",
            "SESSION",
            "SIGNATURE",
        ];
        forest_models::sensitive_key::looks_sensitive(name)
            || name.split('_').any(|word| KEY_MATERIAL.contains(&word))
    }

    fn provider_env(organisation: &str, key: &str, value: &str) -> Result<ProviderEnv, String> {
        private_input_names(value).map_err(|_| {
            format!("metadata key '{key}' must be a JSON object without duplicate names")
        })?;
        let mut env = ProviderEnv::default();
        for (name, value) in string_map(key, value)? {
            provider_env_name(key, &name)?;
            if SecretReference::is_reference(&value) {
                env.refs
                    .push((name, phase_ref(organisation, key, &value, true)?));
            } else if credential_name(&name) || !valid_env_value(&value) {
                return Err(format!(
                    "metadata key '{key}' maps '{name}' to a literal; a credential needs a \
                     secret:// reference, and a plain setting a non-empty value"
                ));
            } else {
                env.settings.push((name, value));
            }
        }
        Ok(env)
    }

    fn parse_phase<'a>(
        organisation: &str,
        metadata: &'a HashMap<String, String>,
        keys: &'a PhaseKeys,
    ) -> Result<PhaseRefs<'a>, String> {
        let aws = metadata
            .get(keys.aws)
            .map(|value| phase_ref(organisation, keys.aws, value, false))
            .transpose()?;
        let inputs = metadata
            .get(keys.inputs)
            .map(|value| phase_ref(organisation, keys.inputs, value, false))
            .transpose()?;
        let ProviderEnv {
            refs: providers,
            settings,
        } = metadata
            .get(keys.providers)
            .map(|value| provider_env(organisation, keys.providers, value))
            .transpose()?
            .unwrap_or_default();
        let roles = metadata.get(keys.roles).map(String::as_str);
        if let Some(roles) = roles {
            if aws.is_none()
                || string_map(keys.roles, roles)?.iter().any(|(account, arn)| {
                    account.is_empty()
                        || arn.trim().is_empty()
                        || arn.contains('\0')
                        || SecretReference::is_reference(arn)
                })
            {
                return Err(format!(
                    "metadata key '{}' requires an AWS secret and a literal role map",
                    keys.roles
                ));
            }
        }
        let single = metadata.get(keys.role).map(String::as_str);
        if let Some(arn) = single
            && (aws.is_none() || roles.is_some() || !iam_role_arn(arn))
        {
            return Err(format!(
                "metadata key '{}' requires an AWS secret and a literal role ARN instead of '{}'",
                keys.role, keys.roles
            ));
        }
        let role = single
            .map(|arn| ("TF_VAR_forest_role_arn", arn))
            .or_else(|| roles.map(|map| ("TF_VAR_forest_role_arns", map)));
        if aws.is_none() && providers.is_empty() && inputs.is_none() {
            return Err(format!(
                "configure '{}', '{}' or '{}' for each Terraform phase",
                keys.aws, keys.providers, keys.inputs
            ));
        }
        Ok(PhaseRefs {
            keys,
            aws,
            providers,
            settings,
            role,
            inputs,
        })
    }

    fn parse<'a>(
        organisation: &str,
        kind: (&str, &str, usize),
        metadata: &'a HashMap<String, String>,
    ) -> Result<([PhaseRefs<'a>; 2], PreviewRefs), String> {
        if kind != ("forest", "terraform", 1) {
            return Err("Terraform phase credentials require forest/terraform@1".into());
        }
        let single = metadata.contains_key(PLAN.role) || metadata.contains_key(APPLY.role);
        for (key, value) in metadata {
            if key == "aws_account_id" {
                if !account_id(value) {
                    return Err(
                        "metadata key 'aws_account_id' requires a 12-digit account ID".into(),
                    );
                }
            } else if !phase_metadata_key(key)
                && (SecretReference::is_reference(value)
                    || (key.to_ascii_lowercase().starts_with("aws_") && key != "aws_region")
                    || key == "forest_role_arns"
                    || (single && key == "forest_role_arn")
                    || forest_models::sensitive_key::looks_sensitive(key))
            {
                return Err(format!(
                    "metadata key '{key}' cannot be combined with Terraform phase credentials"
                ));
            }
        }
        let plan = parse_phase(organisation, metadata, &PLAN)?;
        let apply = parse_phase(organisation, metadata, &APPLY)?;
        if plan.aws.is_some() != apply.aws.is_some() {
            return Err("forest_plan_secret and forest_apply_secret must be set together".into());
        }
        let single =
            |refs: &PhaseRefs<'_>| matches!(refs.role, Some(("TF_VAR_forest_role_arn", _)));
        if single(&plan) != single(&apply) {
            return Err("aws_plan_role_arn and aws_apply_role_arn must be set together".into());
        }
        if plan.inputs.is_some() != apply.inputs.is_some() {
            return Err(
                "forest_plan_private_inputs_secret and forest_apply_private_inputs_secret must be set together"
                    .into(),
            );
        }
        if plan
            .refs()
            .any(|plan| apply.refs().any(|apply| plan.name == apply.name))
        {
            return Err("Terraform plan and apply must reference different secrets".into());
        }
        let inputs = metadata
            .get(PREVIEW_INPUTS)
            .map(|value| phase_ref(organisation, PREVIEW_INPUTS, value, false))
            .transpose()?;
        let providers = metadata
            .get(PREVIEW_PROVIDERS)
            .map(|value| provider_env(organisation, PREVIEW_PROVIDERS, value))
            .transpose()?;
        if inputs.is_some() && plan.inputs.is_none() {
            return Err("preview private inputs require plan/apply private inputs".into());
        }
        if let Some(providers) = &providers
            && !providers
                .refs
                .iter()
                .map(|(k, _)| k)
                .eq(plan.providers.iter().map(|(k, _)| k))
        {
            return Err(
                "Terraform preview provider bindings must cover the plan provider names".into(),
            );
        }
        let preview_refs = inputs
            .iter()
            .chain(providers.iter().flat_map(|p| p.refs.iter().map(|(_, r)| r)));
        for reference in preview_refs {
            if apply.refs().any(|other| other.name == reference.name) {
                return Err("Terraform preview must not reference apply secrets".into());
            }
        }
        Ok(([plan, apply], PreviewRefs { inputs, providers }))
    }

    pub(crate) fn validate_phase_metadata(
        organisation: &str,
        kind: (&str, &str, usize),
        metadata: &HashMap<String, String>,
        sensitive_keys: &[String],
    ) -> Result<(), String> {
        if let Some(value) = metadata.get(GITHUB_MODULES) {
            if !has_phase_credentials(metadata) {
                return Err(format!(
                    "{GITHUB_MODULES} requires Terraform phase credentials"
                ));
            }
            if metadata
                .contains_key(forest_infrastructure::ports::terraform::NORMAL_MODULE_MIRROR_KEY)
            {
                return Err(format!(
                    "{GITHUB_MODULES} cannot be combined with {}",
                    forest_infrastructure::ports::terraform::NORMAL_MODULE_MIRROR_KEY
                ));
            }
            phase_ref(organisation, GITHUB_MODULES, value, false)?;
        }
        if has_phase_credentials(metadata)
            || metadata.contains_key(forest_domain::pr_preview::GITHUB_SOURCE)
        {
            if !metadata.contains_key(crate::services::destination_selector::RELEASE_PROJECT) {
                return Err("Terraform phase credentials require forest_release_project_id".into());
            }
            if sensitive_keys.iter().any(|key| metadata.contains_key(key)) {
                return Err("Terraform phase credential destinations do not accept sensitive metadata; use phase secret references".into());
            }
            parse(organisation, kind, metadata)?;
        }
        Ok(())
    }

    pub(super) struct PhaseEnvironment {
        phase: TerraformPhase,
        env: Vec<(String, Zeroizing<String>)>,
        role: Option<(&'static str, String)>,
        inputs: Option<Arc<PrivateInputs>>,
        module_token: Option<Zeroizing<String>>,
    }

    struct PrivateInputs {
        json: Zeroizing<String>,
        names: HashSet<String>,
    }

    tokio::task_local! {
        static PHASE_ENV: PhaseEnvironment;
    }

    impl PhaseEnvironment {
        pub(super) async fn scope<T>(self, work: impl Future<Output = T>) -> T {
            PHASE_ENV.scope(self, work).await
        }
    }

    pub(crate) fn require_phase(
        metadata: &HashMap<String, String>,
        phase: TerraformPhase,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            !has_phase_credentials(metadata)
                || PHASE_ENV
                    .try_with(|env| env.phase == phase
                        || (phase == TerraformPhase::Plan && env.phase == TerraformPhase::Preview))
                    .unwrap_or_default(),
            "Terraform credentials were not resolved for this phase"
        );
        Ok(())
    }

    pub(crate) fn set_phase_env(command: &mut tokio::process::Command) {
        let _ = PHASE_ENV.try_with(|phase| {
            command.envs(phase.env.iter().map(|(key, value)| (key, value.as_str())));
            if let Some((key, value)) = &phase.role {
                command.env(key, value);
            }
        });
    }

    pub(crate) fn set_module_fetch_env(command: &mut tokio::process::Command) {
        let _ = PHASE_ENV.try_with(|phase| {
            if let Some(token) = &phase.module_token {
                command.envs(github_modules::git_env(token));
            }
        });
    }

    pub(crate) struct PrivateInputFile {
        _file: std::fs::File,
        directory: tempfile::TempDir,
    }

    impl PrivateInputFile {
        pub(crate) fn path(&self) -> std::path::PathBuf {
            self.directory.path().join("inputs.tfvars.json")
        }

        #[cfg(target_os = "linux")]
        fn open(json: &str) -> anyhow::Result<Self> {
            use std::{
                io::Write,
                os::fd::{AsRawFd, FromRawFd},
            };

            // SAFETY: static, NUL-terminated name; successful calls return an owned fd.
            let fd = unsafe {
                libc::memfd_create(c"forest-terraform-inputs".as_ptr(), libc::MFD_CLOEXEC)
            };
            if fd < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
            file.write_all(json.as_bytes())?;
            // Only a symlink can remain after a crash. Its private directory is
            // outside the staged root, and the unnamed file closes with Forest.
            let target = format!("/proc/{}/fd/{}", std::process::id(), file.as_raw_fd());
            let input = Self {
                _file: file,
                directory: tempfile::tempdir()?,
            };
            std::os::unix::fs::symlink(target, input.path())?;
            Ok(input)
        }

        #[cfg(not(target_os = "linux"))]
        fn open(_: &str) -> anyhow::Result<Self> {
            anyhow::bail!("private Terraform inputs require a Linux executor")
        }
    }

    pub(crate) async fn stage_phase_inputs(
        destination: &forest_models::Destination,
        root: &Path,
        step: Option<&str>,
        proposed: bool,
    ) -> anyhow::Result<Option<PrivateInputFile>> {
        let phase = match step {
            Some("plan") if proposed => TerraformPhase::Preview,
            Some("plan") => TerraformPhase::Plan,
            Some("apply") => TerraformPhase::Apply,
            _ => return Ok(None),
        };
        if !has_phase_credentials(&destination.metadata) {
            return Ok(None);
        }
        anyhow::ensure!(
            PHASE_ENV
                .try_with(|env| env.phase == phase)
                .unwrap_or_default(),
            "Terraform command requires the matching credential scope"
        );
        let Some(inputs) = PHASE_ENV.with(|env| env.inputs.clone()) else {
            return Ok(None);
        };
        require_sensitive_inputs(root, &inputs.names).await?;
        Ok(Some(PrivateInputFile::open(&inputs.json)?))
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct AwsCredentials<'a> {
        #[serde(borrow)]
        access_key_id: Cow<'a, str>,
        #[serde(borrow)]
        secret_access_key: Cow<'a, str>,
    }

    fn input_values(json: &str) -> Vec<Zeroizing<String>> {
        fn collect(value: &serde_json::Value, out: &mut Vec<Zeroizing<String>>) {
            match value {
                serde_json::Value::String(text) => out.push(Zeroizing::new(text.clone())),
                serde_json::Value::Array(items) => {
                    out.push(Zeroizing::new(value.to_string()));
                    items.iter().for_each(|v| collect(v, out));
                }
                serde_json::Value::Object(map) => {
                    out.push(Zeroizing::new(value.to_string()));
                    map.values().for_each(|v| collect(v, out));
                }
                serde_json::Value::Number(_) | serde_json::Value::Bool(_) => {
                    out.push(Zeroizing::new(value.to_string()));
                }
                serde_json::Value::Null => {}
            }
        }
        let mut out = Vec::new();
        if let Ok(values) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(json)
        {
            values.values().for_each(|v| collect(v, &mut out));
        }
        out
    }

    fn valid_env_value(value: &str) -> bool {
        !value.trim().is_empty() && !value.contains('\0')
    }

    pub(crate) async fn resolve_for_phase(
        store: &SecretStore,
        destination: &mut forest_models::Destination,
        project: Option<&str>,
        purpose: &str,
        phase: TerraformPhase,
    ) -> anyhow::Result<Resolved> {
        if !has_phase_credentials(&destination.metadata) {
            return super::resolve_destination(store, destination, project, purpose).await;
        }
        let kind = &destination.destination_type;
        let ([plan, apply], preview) = parse(
            &destination.organisation,
            (&kind.organisation, &kind.name, kind.version),
            &destination.metadata,
        )
        .map_err(anyhow::Error::msg)?;
        anyhow::ensure!(
            !destination
                .sensitive_keys
                .iter()
                .any(|key| destination.metadata.contains_key(key)),
            "Terraform phase credential destinations do not accept sensitive metadata"
        );
        let mut active = match phase {
            TerraformPhase::Plan | TerraformPhase::Preview => plan,
            TerraformPhase::Apply => apply,
        };
        let mut provider_key = active.keys.providers;
        let mut inputs_key = active.keys.inputs;
        if phase == TerraformPhase::Preview {
            if let Some(inputs) = preview.inputs {
                active.inputs = Some(inputs);
                inputs_key = PREVIEW_INPUTS;
            }
            if let Some(providers) = preview.providers {
                active.providers = providers.refs;
                active.settings = providers.settings;
                provider_key = PREVIEW_PROVIDERS;
            }
        }
        let mut resolved = Resolved::default();
        let mut env = Vec::with_capacity(
            active.providers.len() + active.settings.len() + 2 * usize::from(active.aws.is_some()),
        );
        if let Some(reference) = active.aws {
            let secret = store
                .resolve_for_terraform(
                    &destination.organisation,
                    &reference.name,
                    purpose,
                    &destination.name,
                )
                .await
                .map_err(|error| resolve_error(active.keys.aws, &reference, error))?;
            let aws: AwsCredentials<'_> = serde_json::from_str(&secret.value).ok()
                .filter(|aws: &AwsCredentials<'_>| valid_env_value(&aws.access_key_id) && valid_env_value(&aws.secret_access_key))
                .ok_or_else(|| anyhow::anyhow!("metadata key '{}' requires a JSON object with non-empty access_key_id and secret_access_key strings", active.keys.aws))?;
            env.push((
                "AWS_ACCESS_KEY_ID".to_owned(),
                Zeroizing::new(aws.access_key_id.into_owned()),
            ));
            env.push((
                "AWS_SECRET_ACCESS_KEY".to_owned(),
                Zeroizing::new(aws.secret_access_key.into_owned()),
            ));
            resolved
                .used
                .push((active.keys.aws.to_owned(), reference, secret.version));
        }
        for (key, reference) in active.providers {
            let secret = store
                .resolve_for_terraform(
                    &destination.organisation,
                    &reference.name,
                    purpose,
                    &destination.name,
                )
                .await
                .map_err(|error| resolve_error(provider_key, &reference, error))?;
            let value = match &reference.key {
                Some(field) => super::select_key(&secret.value, field).map_err(|why| {
                    anyhow::anyhow!(
                        "metadata key '{}' refers to {reference}, but {why}",
                        provider_key
                    )
                })?,
                None => secret.value,
            };
            anyhow::ensure!(
                valid_env_value(&value),
                "metadata key '{}' requires a non-empty environment value without NUL",
                provider_key
            );
            resolved
                .used
                .push((format!("{provider_key} ({key})"), reference, secret.version));
            env.push((key, value));
        }
        let inputs = if let Some(reference) = active.inputs {
            let secret = store
                .resolve_for_terraform(
                    &destination.organisation,
                    &reference.name,
                    purpose,
                    &destination.name,
                )
                .await
                .map_err(|error| resolve_error(inputs_key, &reference, error))?;
            let names = private_input_names(&secret.value)?;
            anyhow::ensure!(
                !names.is_empty()
                    && names.iter().all(|name| {
                        let mut bytes = name.bytes();
                        bytes
                            .next()
                            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                            && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                            && !destination.metadata.contains_key(name)
                            && !matches!(name.as_str(), "forest_role_arn" | "forest_role_arns")
                    }),
                "private Terraform inputs must name distinct root variables, not metadata or phase roles"
            );
            resolved
                .used
                .push((inputs_key.to_owned(), reference, secret.version));
            Some(Arc::new(PrivateInputs {
                json: secret.value,
                names,
            }))
        } else {
            None
        };
        let module_token = match destination.metadata.get(GITHUB_MODULES) {
            Some(value) => {
                let reference = phase_ref(&destination.organisation, GITHUB_MODULES, value, false)
                    .map_err(anyhow::Error::msg)?;
                let used_by = forest_models::secret_policy::SecretUse {
                    destination: Some(destination.name.clone()),
                    environment: Some(destination.environment.clone()),
                    project: project.map(str::to_string),
                    integration: None,
                };
                let secret = store
                    .resolve(
                        &destination.organisation,
                        &reference.name,
                        purpose,
                        &used_by,
                    )
                    .await
                    .map_err(|error| resolve_error(GITHUB_MODULES, &reference, error))?;
                let token = github_modules::installation_token(&secret.value)
                    .await
                    .with_context(|| format!("metadata key '{GITHUB_MODULES}'"))?;
                resolved
                    .used
                    .push((GITHUB_MODULES.to_owned(), reference, secret.version));
                Some(Zeroizing::new(token))
            }
            None => None,
        };
        resolved.masks = Masks::new(
            env.iter()
                .map(|(_, value)| value.clone())
                .chain(module_token.clone())
                .chain(
                    module_token
                        .as_ref()
                        .map(|token| Zeroizing::new(github_modules::git_basic_auth(token))),
                )
                .chain(inputs.iter().flat_map(|inputs| input_values(&inputs.json))),
        );
        env.extend(
            active
                .settings
                .into_iter()
                .map(|(key, value)| (key, Zeroizing::new(value))),
        );
        resolved.phase = Some(PhaseEnvironment {
            phase,
            env,
            role: active.role.map(|(key, value)| (key, value.to_owned())),
            inputs,
            module_token,
        });
        Ok(resolved)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const KIND: (&str, &str, usize) = ("forest", "terraform", 1);

        #[test]
        fn private_input_collections_and_their_leaves_become_masks() {
            let values = input_values(r#"{"a":"one","b":{"c":["two",3,true]},"d":null}"#);
            let mut values: Vec<&str> = values.iter().map(|v| v.as_str()).collect();
            values.sort_unstable();
            assert_eq!(
                values,
                [
                    "3",
                    r#"["two",3,true]"#,
                    "one",
                    "true",
                    "two",
                    r#"{"c":["two",3,true]}"#
                ]
            );
        }

        #[test]
        fn the_github_modules_secret_needs_phase_credentials_and_a_whole_reference() {
            let config = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
                pairs
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                    .collect()
            };
            let phased = [
                (
                    "forest_release_project_id",
                    "23a6f987-0851-4d1f-be43-d2343a28754c",
                ),
                (PLAN.aws, "secret://example/plan"),
                (APPLY.aws, "secret://example/apply"),
            ];
            let with = |value| {
                let mut pairs = phased.to_vec();
                pairs.push((GITHUB_MODULES, value));
                config(&pairs)
            };
            assert!(
                validate_phase_metadata("example", KIND, &with("secret://example/app"), &[])
                    .is_ok()
            );
            assert!(
                validate_phase_metadata(
                    "example",
                    KIND,
                    &with("secret://example/app#private_key"),
                    &[]
                )
                .is_err()
            );
            assert!(
                validate_phase_metadata("example", KIND, &with("secret://other/app"), &[]).is_err()
            );
            assert!(
                validate_phase_metadata(
                    "example",
                    KIND,
                    &config(&[(GITHUB_MODULES, "secret://example/app")]),
                    &[]
                )
                .is_err()
            );
            let mut mirrored = with("secret://example/app");
            mirrored.insert(
                forest_infrastructure::ports::terraform::NORMAL_MODULE_MIRROR_KEY.into(),
                "required".into(),
            );
            assert!(validate_phase_metadata("example", KIND, &mirrored, &[]).is_err());
        }

        #[test]
        fn ambiguous_or_unscoped_terraform_credentials_are_rejected() {
            let config: HashMap<String, String> = [
                (
                    "forest_release_project_id",
                    "23a6f987-0851-4d1f-be43-d2343a28754c",
                ),
                (PLAN.aws, "secret://example/plan"),
                (APPLY.aws, "secret://example/apply"),
                (
                    PLAN.roles,
                    r#"{"example":"arn:aws:iam::111111111111:role/Plan"}"#,
                ),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
            assert!(validate_phase_metadata("example", KIND, &config, &[]).is_ok());
            assert!(
                validate_phase_metadata("example", ("forest", "flux", 1), &config, &[]).is_err()
            );
            assert!(validate_phase_metadata("example", KIND, &config, &[PLAN.aws.into()]).is_err());
            for (key, value) in [
                (PLAN.aws, "secret://example/apply"),
                (PLAN.aws, "secret://other/plan"),
                (PLAN.aws, "secret://example/plan#access_key_id"),
                (PLAN.aws, "raw-key"),
                (
                    PLAN.aws,
                    "secret://example/accidentally-pasted-private-value!",
                ),
                (PLAN.roles, "secret://example/roles"),
                (PLAN.roles, r#"{"account":false}"#),
                (PLAN.roles, r#"{"account":"secret://example/roles"}"#),
                (
                    PLAN.providers,
                    r#"{"LD_PRELOAD":"secret://example/danger"}"#,
                ),
                (
                    PLAN.providers,
                    r#"{"HUBSPOT_ACCESS_TOKEN":"secret://example/apply"}"#,
                ),
                (
                    PLAN.providers,
                    r#"{"AWS_ACCESS_KEY_ID":"secret://example/danger"}"#,
                ),
                (PLAN.providers, r#"{"TF_CLI_ARGS_PLAN":"-destroy"}"#),
                (
                    PLAN.providers,
                    r#"{"NETRC":"/proc/1/root/home/other/.netrc"}"#,
                ),
                (
                    PLAN.providers,
                    r#"{"accidentally-pasted-private-value":"secret://example/token"}"#,
                ),
                (
                    PLAN.providers,
                    r#"{"ACME_API_TOKEN":"accidentally-pasted-private-value"}"#,
                ),
                (
                    PLAN.providers,
                    r#"{"ARM_CLIENT_CERTIFICATE":"accidentally-pasted-private-value"}"#,
                ),
                (
                    PLAN.providers,
                    r#"{"ACME_API_TOKEN":"secret://example/accidentally-pasted-private-value!"}"#,
                ),
                (PLAN.providers, r#"{"ACME_REGION":" "}"#),
                (
                    PLAN.providers,
                    r#"{"ACME_API_TOKEN":"secret://example/read","ACME_API_TOKEN":"x"}"#,
                ),
                ("aws_credentials", "server"),
                ("aws_access_key_id", "bogus-key"),
                ("forest_role_arns", "{}"),
                ("aws_account_id", "secret://example/account"),
                ("alias", "secret://example/apply"),
            ] {
                let mut invalid = config.clone();
                invalid.insert(key.into(), value.into());
                let error = validate_phase_metadata("example", KIND, &invalid, &[]).expect_err(key);
                assert!(!error.contains("accidentally-pasted-private-value"));
            }
            let mut missing = config.clone();
            missing.remove(APPLY.aws);
            assert!(validate_phase_metadata("example", KIND, &missing, &[]).is_err());
            let mut unowned = config;
            unowned.remove(crate::services::destination_selector::RELEASE_PROJECT);
            assert!(validate_phase_metadata("example", KIND, &unowned, &[]).is_err());
        }

        #[test]
        fn single_account_roles_select_only_the_matching_phase() {
            let metadata: HashMap<_, _> = [
                (PLAN.aws, "secret://example/plan"),
                (APPLY.aws, "secret://example/apply"),
                (PLAN.role, "arn:aws:iam::111111111111:role/Plan"),
                (APPLY.role, "arn:aws:iam::111111111111:role/Apply"),
                ("aws_account_id", "111111111111"),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
            let ([plan, apply], _) = parse("example", KIND, &metadata).unwrap();
            assert_eq!(
                plan.role,
                Some(("TF_VAR_forest_role_arn", &metadata[PLAN.role][..]))
            );
            assert_eq!(
                apply.role,
                Some(("TF_VAR_forest_role_arn", &metadata[APPLY.role][..]))
            );

            for arn in [
                "arn:",
                "arn:aws:iam::111111111111:user/NotARole",
                "arn:aws:iam::111111111111:role/",
            ] {
                let mut invalid = metadata.clone();
                invalid.insert(PLAN.role.into(), arn.into());
                assert!(parse("example", KIND, &invalid).is_err());
            }
            let mut direct = metadata.clone();
            direct.insert("forest_role_arn".into(), metadata[PLAN.role].clone());
            assert!(parse("example", KIND, &direct).is_err());
            let mut legacy = HashMap::from([(PLAN.role.to_owned(), metadata[PLAN.role].clone())]);
            assert!(!has_phase_credentials(&legacy));
            legacy.insert(PLAN.role.into(), "secret://other/role".into());
            assert!(super::super::validate_metadata("example", &legacy).is_err());

            let mut existing_split = metadata.clone();
            existing_split.remove(PLAN.role);
            existing_split.remove(APPLY.role);
            existing_split.insert("forest_plan_role_arn".into(), "ordinary-root-input".into());
            existing_split.insert(
                PLAN.roles.into(),
                r#"{"111111111111":"arn:aws:iam::111111111111:role/Plan"}"#.into(),
            );
            assert!(parse("example", KIND, &existing_split).is_ok());
            assert!(!phase_metadata_key("forest_plan_role_arn"));

            let mut mixed = metadata;
            mixed.insert(
                APPLY.roles.into(),
                r#"{"111111111111":"arn:aws:iam::111111111111:role/Other"}"#.into(),
            );
            assert!(parse("example", KIND, &mixed).is_err());
            mixed.remove(APPLY.role);
            assert!(parse("example", KIND, &mixed).is_err());
        }

        #[test]
        fn private_inputs_need_distinct_whole_grants_for_both_phases() {
            let plan = "secret://example/plan";
            let mut metadata = HashMap::from([(PLAN.inputs.into(), plan.into())]);
            for invalid in [
                None,
                Some(plan),
                Some("secret://example/apply#field"),
                Some("secret://other/apply"),
            ] {
                if let Some(value) = invalid {
                    metadata.insert(APPLY.inputs.into(), value.into());
                }
                assert!(parse("example", KIND, &metadata).is_err());
            }
            metadata.insert(APPLY.inputs.into(), "secret://example/apply".into());
            assert!(parse("example", KIND, &metadata).is_ok());
        }

        #[test]
        fn both_phases_can_use_provider_tokens_without_aws_keys() {
            let metadata = [
                (
                    "forest_release_project_id",
                    "23a6f987-0851-4d1f-be43-d2343a28754c",
                ),
                (
                    PLAN.providers,
                    r#"{"CLOUDFLARE_API_TOKEN":"secret://example/read"}"#,
                ),
                (
                    APPLY.providers,
                    r#"{"CLOUDFLARE_API_TOKEN":"secret://example/write"}"#,
                ),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
            assert!(validate_phase_metadata("example", KIND, &metadata, &[]).is_ok());
        }

        fn phase_metadata(pairs: &[(&str, &str)]) -> HashMap<String, String> {
            [(
                "forest_release_project_id",
                "23a6f987-0851-4d1f-be43-d2343a28754c",
            )]
            .iter()
            .chain(pairs)
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
        }

        #[test]
        fn a_destination_names_its_own_provider_environment() {
            let metadata = phase_metadata(&[
                (
                    PLAN.providers,
                    r#"{"ACME_API_TOKEN":"secret://example/read#token","ACME_REGION":"eu"}"#,
                ),
                (
                    APPLY.providers,
                    r#"{"ACME_API_TOKEN":"secret://example/write","ACME_REGION":"eu"}"#,
                ),
            ]);
            let ([plan, apply], _) = parse("example", KIND, &metadata).map_err(drop).unwrap();
            assert_eq!(plan.providers[0].1.key.as_deref(), Some("token"));
            for phase in [plan, apply] {
                assert_eq!(phase.providers.len(), 1);
                assert_eq!(phase.providers[0].0, "ACME_API_TOKEN");
                assert_eq!(phase.settings, [("ACME_REGION".into(), "eu".into())]);
            }
        }

        #[test]
        fn plain_settings_alone_are_not_phase_credentials() {
            let metadata = phase_metadata(&[
                (PLAN.providers, r#"{"ACME_REGION":"eu"}"#),
                (APPLY.providers, r#"{"ACME_REGION":"eu"}"#),
            ]);
            assert!(validate_phase_metadata("example", KIND, &metadata, &[]).is_err());
        }

        #[test]
        fn a_preview_can_use_plan_secrets_without_a_github_source_but_not_apply_secrets() {
            let base = [
                (
                    PLAN.providers,
                    r#"{"ACME_API_TOKEN":"secret://example/read","ACME_REGION":"eu"}"#,
                ),
                (
                    APPLY.providers,
                    r#"{"ACME_API_TOKEN":"secret://example/write"}"#,
                ),
                (PLAN.inputs, "secret://example/plan-inputs"),
                (APPLY.inputs, "secret://example/apply-inputs"),
            ];
            let with = |preview: &str, inputs: &str| {
                let mut pairs = base.to_vec();
                pairs.push((PREVIEW_PROVIDERS, preview));
                pairs.push((PREVIEW_INPUTS, inputs));
                parse("example", KIND, &phase_metadata(&pairs)).map(|_| ())
            };
            let plan = r#"{"ACME_API_TOKEN":"secret://example/read"}"#;
            let plan_inputs = "secret://example/plan-inputs";
            assert!(with(plan, plan_inputs).is_ok());
            assert!(with(plan, "secret://example/apply-inputs").is_err());
            for invalid in [
                r#"{"ACME_REGION":"eu"}"#,
                r#"{"OTHER_API_TOKEN":"secret://example/preview"}"#,
                r#"{"ACME_API_TOKEN":"secret://example/write"}"#,
                r#"{"ACME_API_TOKEN":"secret://example/preview","LD_PRELOAD":"x"}"#,
            ] {
                assert!(with(invalid, plan_inputs).is_err(), "{invalid}");
            }
        }
    }
}

pub(crate) use terraform::{
    GITHUB_MODULES, PrivateInputFile, TerraformPhase, has_phase_credentials, phase_metadata_key,
    require_phase, resolve_for_phase, set_module_fetch_env, set_phase_env, stage_phase_inputs,
    validate_phase_metadata,
};

const MASK: &str = "***";
const MIN_MASKED_LINE: usize = 4;

#[derive(Clone, Default)]
pub struct Masks(Arc<Vec<Zeroizing<String>>>);

impl Masks {
    pub fn new(values: impl IntoIterator<Item = Zeroizing<String>>) -> Self {
        let mut masks = Vec::new();
        for value in values {
            if value.is_empty() {
                continue;
            }
            for line in value
                .lines()
                .map(str::trim)
                .filter(|line| value.contains('\n') && line.len() >= MIN_MASKED_LINE)
            {
                mask_spellings(Zeroizing::new(line.to_owned()), &mut masks);
            }
            mask_spellings(value, &mut masks);
        }
        masks.sort_unstable_by(|a, b| {
            b.len()
                .cmp(&a.len())
                .then_with(|| a.as_str().cmp(b.as_str()))
        });
        masks.dedup_by(|a, b| a.as_str() == b.as_str());
        Self(Arc::new(masks))
    }

    pub(crate) fn extended(&self, values: impl IntoIterator<Item = Zeroizing<String>>) -> Self {
        let extra = Self::new(values);
        if extra.is_empty() {
            return self.clone();
        }
        Self(Arc::new(
            self.0.iter().chain(extra.0.iter()).cloned().collect(),
        ))
    }

    // Only newline-spanning literals can be incomplete after a whole line.
    pub(crate) fn awaits_more(&self, text: &str) -> bool {
        self.0.iter().any(|mask| {
            mask.match_indices('\n').any(|(i, _)| {
                let end = i + 1;
                end < mask.len() && text.ends_with(&mask[..end])
            })
        })
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn apply(&self, text: &str) -> String {
        // Find matches in the original, not in text altered by another mask.
        // Overlapping matches hide their union without exposing either suffix.
        let mut ranges = Vec::new();
        for mask in self.0.iter() {
            let mut start = 0;
            while let Some(i) = text[start..].find(mask.as_str()) {
                start += i;
                ranges.push((start, start + mask.len()));
                start += text[start..].chars().next().unwrap().len_utf8();
            }
        }
        if ranges.is_empty() {
            return text.to_owned();
        }
        ranges.sort_unstable();
        let mut out = String::new();
        let mut consumed = 0;
        for (start, end) in ranges {
            if start >= consumed {
                out.push_str(&text[consumed..start]);
                out.push_str(MASK);
            }
            consumed = consumed.max(end);
        }
        out.push_str(&text[consumed..]);
        out
    }
}

fn mask_spellings(value: Zeroizing<String>, out: &mut Vec<Zeroizing<String>>) {
    use base64::{Engine as _, engine::general_purpose};
    use std::fmt::Write as _;

    for engine in [
        general_purpose::STANDARD,
        general_purpose::STANDARD_NO_PAD,
        general_purpose::URL_SAFE,
        general_purpose::URL_SAFE_NO_PAD,
    ] {
        out.push(Zeroizing::new(engine.encode(value.as_bytes())));
    }
    let mut json =
        Zeroizing::new(serde_json::to_string(value.as_str()).expect("string serializes"));
    json.pop();
    json.remove(0);
    // OpenTofu quotes literal interpolation and directive introducers in HCL.
    if json.contains("${") || json.contains("%{") {
        let template = Zeroizing::new(json.replace("${", "$${"));
        out.push(Zeroizing::new(template.replace("%{", "%%{")));
    }
    out.push(json);

    for form in [false, true] {
        let mut upper = Zeroizing::new(String::new());
        let mut lower = Zeroizing::new(String::new());
        for b in value.bytes() {
            match b {
                b' ' if form => {
                    upper.push('+');
                    lower.push('+');
                }
                b if b.is_ascii_alphanumeric()
                    || b"-._".contains(&b)
                    || b == if form { b'*' } else { b'~' } =>
                {
                    upper.push(char::from(b));
                    lower.push(char::from(b));
                }
                b => {
                    write!(*upper, "%{b:02X}").unwrap();
                    write!(*lower, "%{b:02x}").unwrap();
                }
            }
        }
        out.push(upper);
        out.push(lower);
    }
    out.push(value);
}

#[derive(Default)]
pub struct Resolved {
    pub masks: Masks,
    pub keys: Vec<String>,
    used: Vec<(String, SecretReference, i64)>,
    phase: Option<terraform::PhaseEnvironment>,
}

impl Resolved {
    pub(crate) async fn scope<T>(self, work: impl Future<Output = T>) -> T {
        match self.phase {
            Some(phase) => phase.scope(work).await,
            None => work.await,
        }
    }
}

pub fn log_used(logger: &DestinationLogger, resolved: &Resolved) {
    for (key, reference, version) in &resolved.used {
        logger.log_stdout(&format!("forest: {key} = {reference} (version {version})"));
    }
}

pub fn release_purpose(release_id: uuid::Uuid, destination: &str) -> String {
    format!("release:{release_id}/destination:{destination}")
}

pub fn validate_metadata(
    organisation: &str,
    metadata: &HashMap<String, String>,
) -> Result<(), String> {
    let mut keys: Vec<&String> = metadata.keys().collect();
    keys.sort();
    let split = has_phase_credentials(metadata);
    for key in keys {
        if !split || !phase_metadata_key(key) {
            reference_for(organisation, key, &metadata[key])?;
        }
    }
    Ok(())
}

pub fn raw_credential_warnings(
    organisation: &str,
    destination: &str,
    metadata: &HashMap<String, String>,
) -> Vec<String> {
    let mut keys: Vec<&String> = metadata
        .iter()
        .filter(|(key, value)| {
            !value.is_empty()
                && !SecretReference::is_reference(value)
                && forest_models::sensitive_key::looks_sensitive(key)
        })
        .map(|(key, _)| key)
        .collect();
    keys.sort();
    keys.into_iter()
        .map(|key| {
            format!(
                "metadata key '{key}' looks like a credential and holds a raw value, which stays \
                 in the destination's history. Move it into an organisation secret: \
                 `forest destination metadata move-to-secret --name {destination} --key {key} \
                 --secret <name> -o {organisation}`, then rotate the credential"
            )
        })
        .collect()
}

fn reference_for(
    organisation: &str,
    key: &str,
    value: &str,
) -> Result<Option<SecretReference>, String> {
    let Some(parsed) = SecretReference::parse(value) else {
        return Ok(None);
    };
    let reference = parsed.map_err(|e| format!("metadata key '{key}': {e}"))?;
    if reference.organisation != organisation {
        return Err(format!(
            "metadata key '{key}' refers to {reference}, which belongs to another organisation; \
             a destination in '{organisation}' may only use secrets of '{organisation}'"
        ));
    }
    Ok(Some(reference))
}

/// Overwrites each referenced metadata value in place with the plaintext, and
/// audits every resolve under `purpose`. `project` is checked against the
/// secrets' `project:` selectors; `None` matches none of them.
pub async fn resolve_destination(
    store: &SecretStore,
    destination: &mut Destination,
    project: Option<&str>,
    purpose: &str,
) -> anyhow::Result<Resolved> {
    anyhow::ensure!(
        !has_phase_credentials(&destination.metadata),
        "Terraform phase credential resolution requires an explicit execution phase"
    );
    anyhow::ensure!(
        !destination.metadata.contains_key(GITHUB_MODULES),
        "{GITHUB_MODULES} requires Terraform phase credentials"
    );
    let used_by = SecretUse {
        destination: Some(destination.name.clone()),
        environment: Some(destination.environment.clone()),
        project: project.map(str::to_string),
        integration: None,
    };
    let mut refs: Vec<(String, SecretReference)> = Vec::new();
    for (key, value) in &destination.metadata {
        if let Some(reference) =
            reference_for(&destination.organisation, key, value).map_err(anyhow::Error::msg)?
        {
            refs.push((key.clone(), reference));
        }
    }
    refs.sort_by(|a, b| a.0.cmp(&b.0));

    let mut values: Vec<_> = destination
        .metadata
        .iter()
        .filter(|(key, value)| {
            (destination.sensitive_keys.contains(key)
                || forest_models::sensitive_key::looks_sensitive(key))
                && !SecretReference::is_reference(value)
        })
        .map(|(_, value)| Zeroizing::new(value.clone()))
        .collect();
    let mut keys = Vec::with_capacity(refs.len());
    let mut used = Vec::with_capacity(refs.len());
    for (key, reference) in refs {
        let resolved = store
            .resolve(&reference.organisation, &reference.name, purpose, &used_by)
            .await
            .map_err(|e| resolve_error(&key, &reference, e))?;
        let value = match &reference.key {
            Some(field) => select_key(&resolved.value, field).map_err(|why| {
                anyhow::anyhow!("metadata key '{key}' refers to {reference}, but {why}")
            })?,
            None => resolved.value,
        };
        destination
            .metadata
            .insert(key.clone(), value.as_str().to_string());
        values.push(value);
        used.push((key.clone(), reference, resolved.version));
        keys.push(key);
    }

    Ok(Resolved {
        masks: Masks::new(values),
        keys,
        used,
        ..Default::default()
    })
}

/// One top-level string field of a JSON-object value. Anything else fails, so
/// a typo never reaches a destination as an empty or structured value.
fn select_key(value: &str, field: &str) -> Result<Zeroizing<String>, String> {
    let parsed: serde_json::Value = serde_json::from_str(value)
        .map_err(|_| "the secret's value is not a JSON object".to_string())?;
    let object = parsed
        .as_object()
        .ok_or_else(|| "the secret's value is not a JSON object".to_string())?;
    match object.get(field) {
        Some(serde_json::Value::String(selected)) => Ok(Zeroizing::new(selected.clone())),
        Some(_) => Err(format!("its field '{field}' is not a string")),
        None => Err(format!("it has no field '{field}'")),
    }
}

fn resolve_error(key: &str, reference: &SecretReference, e: SecretError) -> anyhow::Error {
    match e {
        SecretError::NotFound(_) => anyhow::anyhow!(
            "metadata key '{key}' refers to {reference}, which does not exist; set it with \
             `forest secret set {} -o {}`",
            reference.name,
            reference.organisation
        ),
        SecretError::NotConfigured => anyhow::anyhow!(
            "metadata key '{key}' refers to {reference}, but this Forest server has no secret \
             store configured"
        ),
        e @ (SecretError::Denied { .. } | SecretError::Disabled { .. }) => {
            anyhow::anyhow!("metadata key '{key}' refers to {reference}, but {e}")
        }
        e => anyhow::anyhow!("could not resolve {reference} for metadata key '{key}': {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn masks(values: &[&str]) -> Masks {
        Masks::new(values.iter().map(|v| Zeroizing::new(v.to_string())))
    }

    #[test]
    fn a_resolved_value_is_masked_wherever_it_appears() {
        let m = masks(&["s3cr3t-value"]);
        assert_eq!(
            m.apply("token=s3cr3t-value and again s3cr3t-value"),
            "token=*** and again ***"
        );
        assert_eq!(m.apply("nothing here"), "nothing here");
    }

    #[test]
    fn masks_literal_base64_json_and_url_spellings() {
        let m = masks(&["secret /+\"?"]);
        for spelling in [
            "secret /+\"?",
            "c2VjcmV0IC8rIj8=",
            "c2VjcmV0IC8rIj8",
            r#"secret /+\"?"#,
            "secret%20%2F%2B%22%3F",
            "secret+%2f%2b%22%3f",
        ] {
            assert_eq!(m.apply(&format!("<{spelling}>")), "<***>");
        }
        let m = masks(&["abc", "bcd"]);
        assert_eq!(m.apply("abcd"), "***");
        let basic = forest_infrastructure::ports::terraform::github_modules::git_basic_auth(
            "synthetic-token",
        );
        let m = masks(&[&basic]);
        assert_eq!(
            m.apply(&format!("Authorization: Basic {basic}")),
            "Authorization: Basic ***"
        );
        let m = masks(&["token-${value}-%{value}-\""]);
        assert_eq!(
            m.apply(r#"value = "token-$${value}-%%{value}-\"""#),
            r#"value = "***""#
        );
    }

    #[test]
    fn a_longer_value_is_masked_before_a_value_it_contains() {
        let m = masks(&["abc", "abcdef"]);
        assert_eq!(m.apply("x abcdef y abc"), "x *** y ***");
    }

    #[test]
    fn each_line_of_a_multi_line_value_is_masked_on_its_own() {
        let m = masks(&["-----BEGIN KEY-----\nAAAABBBBCCCC\n-----END KEY-----"]);
        assert_eq!(m.apply("line: AAAABBBBCCCC"), "line: ***");
    }

    #[test]
    fn an_empty_value_masks_nothing() {
        let m = masks(&[""]);
        assert!(m.is_empty());
        assert_eq!(m.apply("abc"), "abc");
    }

    #[test]
    fn a_reference_to_the_destinations_own_organisation_is_accepted() {
        let metadata = HashMap::from([
            (
                "forest_token".to_string(),
                "secret://acme/runs-token".to_string(),
            ),
            ("region".to_string(), "eu-west-1".to_string()),
        ]);
        assert_eq!(validate_metadata("acme", &metadata), Ok(()));
    }

    #[test]
    fn a_reference_to_another_organisation_is_refused() {
        let metadata = HashMap::from([(
            "forest_token".to_string(),
            "secret://other/runs-token".to_string(),
        )]);
        let err = validate_metadata("acme", &metadata).unwrap_err();
        assert!(err.contains("another organisation"), "{err}");
        assert!(err.contains("forest_token"), "{err}");
    }

    #[test]
    fn a_malformed_reference_is_refused_with_its_key() {
        let metadata = HashMap::from([("token".to_string(), "secret://acme".to_string())]);
        let err = validate_metadata("acme", &metadata).unwrap_err();
        assert!(err.starts_with("metadata key 'token'"), "{err}");
    }

    #[test]
    fn a_key_selects_one_string_field_of_a_json_object() {
        let value = r#"{"access_key":"AKIAEXAMPLE","secret_key":"not-a-real-key","n":1}"#;
        assert_eq!(
            select_key(value, "secret_key").unwrap().as_str(),
            "not-a-real-key"
        );
    }

    #[test]
    fn a_missing_field_a_non_string_or_a_non_object_fails() {
        let value = r#"{"a":"x","n":1,"o":{"b":"y"}}"#;
        assert!(
            select_key(value, "missing")
                .unwrap_err()
                .contains("no field 'missing'")
        );
        assert!(select_key(value, "n").unwrap_err().contains("not a string"));
        assert!(select_key(value, "o").unwrap_err().contains("not a string"));
        for not_an_object in ["plain-token", "[\"a\"]", "\"a\"", ""] {
            assert!(
                select_key(not_an_object, "a")
                    .unwrap_err()
                    .contains("not a JSON object"),
                "{not_an_object}"
            );
        }
    }

    #[test]
    fn the_failure_never_contains_the_value() {
        let value = r#"{"other":"do-not-print-this"}"#;
        let err = select_key(value, "secret_key").unwrap_err();
        assert!(!err.contains("do-not-print-this"), "{err}");
        let err = select_key("do-not-print-this", "k").unwrap_err();
        assert!(!err.contains("do-not-print-this"), "{err}");
    }

    #[test]
    fn a_reference_with_a_key_is_accepted_in_metadata() {
        let metadata = HashMap::from([(
            "aws_secret_access_key".to_string(),
            "secret://acme/deployer#secret_key".to_string(),
        )]);
        assert_eq!(validate_metadata("acme", &metadata), Ok(()));
    }

    #[test]
    fn a_raw_value_under_a_credential_key_is_warned_about_once() {
        let metadata = HashMap::from([
            ("git_token".to_string(), "not-a-real-token".to_string()),
            ("forest_token".to_string(), "secret://acme/runs".to_string()),
            ("api_key".to_string(), String::new()),
            ("region".to_string(), "eu-west-1".to_string()),
        ]);
        let warnings = raw_credential_warnings("acme", "prod", &metadata);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("'git_token'"), "{}", warnings[0]);
        assert!(
            warnings[0].contains("move-to-secret --name prod --key git_token"),
            "{}",
            warnings[0]
        );
        assert!(!warnings[0].contains("not-a-real-token"), "{}", warnings[0]);
    }

    #[test]
    fn the_purpose_names_the_release_and_destination() {
        let id = uuid::Uuid::nil();
        assert_eq!(
            release_purpose(id, "prod"),
            format!("release:{id}/destination:prod")
        );
    }
}
