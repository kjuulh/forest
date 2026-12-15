use std::fs;
#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;

use super::*;

const STATE_ID: &str = "hubspot.example";
const ENGINE: &str = "1.13.11";
const SENTINEL: &str = "synthetic-only-never-publish";
const KEY: &[u8; 32] = &[11; 32];
const STATE: &[u8] = br#"{
  "version": 4,
  "terraform_version": "1.13.11",
  "serial": 1,
  "lineage": "503d2dfd-83b8-4870-8d0b-a57639576b48",
  "outputs": {},
  "resources": [{
    "mode": "managed",
    "type": "terraform_data",
    "name": "existing",
    "provider": "provider[\"terraform.io/builtin/terraform\"]",
    "instances": [{
      "schema_version": 0,
      "attributes": {
        "id": "fixture-id",
        "input": {"value": "existing", "type": "string"},
        "output": {"value": "existing", "type": "string"},
        "triggers_replace": null
      },
      "sensitive_attributes": []
    }]
  }]
}"#;

fn fixture() -> BTreeMap<&'static str, String> {
    BTreeMap::from([
        (".terraform.lock.hcl", "".into()),
        (
            "forest.cue",
            "invalid CUE: never rendered or executed".into(),
        ),
        (
            "forest_override.tf",
            "terraform {\n  backend \"http\" {}\n}\n".into(),
        ),
        (
            "main.tf",
            r#"
resource "terraform_data" "existing" { input = "existing" }
resource "terraform_data" "new" { input = var.hubspot_access_token }
"#
            .into(),
        ),
        ("properties.tf", "".into()),
        (
            "providers.tf",
            "terraform {\n  cloud {\n    workspaces { name = \"legacy\" }\n  }\n}\n".into(),
        ),
        (
            "variables.tf",
            "variable \"hubspot_access_token\" {\n  type = string\n  sensitive = true\n}\n".into(),
        ),
    ])
}

fn hashes(files: &BTreeMap<&'static str, String>) -> BTreeMap<&'static str, String> {
    files
        .iter()
        .map(|(name, text)| (*name, digest(text.as_bytes())))
        .collect()
}

fn attestation<'a>(
    hashes: &'a BTreeMap<&'a str, String>,
    state_sha256: &'a str,
    engine_sha256: &'a str,
) -> Attestation<'a> {
    Attestation {
        files_sha256: hashes,
        state_id: STATE_ID,
        state_sha256,
        engine_version: ENGINE,
        engine_sha256,
        credential_version: 7,
        expires_at: Utc::now() + chrono::TimeDelta::seconds(30),
    }
}

#[test]
fn a_modified_cue_wrong_file_set_or_unbounded_blob_cannot_enter_the_workspace() {
    let mut files = fixture();
    let pins = hashes(&files);
    let state_sha256 = digest(STATE);
    let engine_sha256 = digest(b"fixture engine");
    let attested = attestation(&pins, &state_sha256, &engine_sha256);
    let state = Snapshot {
        state_id: STATE_ID,
        bytes: STATE,
    };
    let credential = ReadOnlyCredential {
        version: 7,
        value: SENTINEL,
    };

    files.insert("forest.cue", "unreviewed".into());
    assert_eq!(
        validate(&attested, &files, &state, &credential),
        Err(PlanError::InvalidSource)
    );
    files = fixture();
    files.remove("variables.tf");
    files.insert("danger.auto.tfvars", "".into());
    let pins = hashes(&files);
    let attested = attestation(&pins, &state_sha256, &engine_sha256);
    assert_eq!(
        validate(&attested, &files, &state, &credential),
        Err(PlanError::InvalidSource)
    );
    files = fixture();
    files.insert("properties.tf", " ".repeat(MAX_FILE_BYTES + 1));
    let pins = hashes(&files);
    let attested = attestation(&pins, &state_sha256, &engine_sha256);
    assert_eq!(
        validate(&attested, &files, &state, &credential),
        Err(PlanError::InvalidSource)
    );
}

#[test]
fn state_locator_hash_and_credential_version_must_match_independently() {
    let files = fixture();
    let pins = hashes(&files);
    let state_sha256 = digest(STATE);
    let engine_sha256 = digest(b"fixture engine");
    let attested = attestation(&pins, &state_sha256, &engine_sha256);
    let credential = ReadOnlyCredential {
        version: 7,
        value: SENTINEL,
    };
    for (state_id, bytes) in [
        ("hubspot.other", STATE),
        (STATE_ID, b"{}"),
        (STATE_ID, b""),
    ] {
        assert_eq!(
            validate(&attested, &files, &Snapshot { state_id, bytes }, &credential),
            Err(PlanError::InvalidSnapshot)
        );
    }
    let state = Snapshot {
        state_id: STATE_ID,
        bytes: STATE,
    };
    for (version, value) in [(6, SENTINEL), (7, " ")] {
        assert_eq!(
            validate(&attested, &files, &state, &ReadOnlyCredential { version, value }),
            Err(PlanError::InvalidCredential)
        );
    }
}

#[tokio::test]
async fn an_expired_attestation_cannot_start_a_preview() {
    let files = fixture();
    let pins = hashes(&files);
    let state_sha256 = digest(STATE);
    let engine_sha256 = digest(b"fixture engine");
    let mut attested = attestation(&pins, &state_sha256, &engine_sha256);
    attested.expires_at = Utc::now();
    assert_eq!(
        run(
            &attested,
            &files,
            Snapshot { state_id: STATE_ID, bytes: STATE },
            ReadOnlyCredential { version: 7, value: SENTINEL },
            KEY,
        )
        .await,
        Err(PlanError::Expired)
    );
}

#[test]
fn the_catalog_cannot_substitute_an_engine_with_the_same_version() {
    let catalog = tempfile::tempdir().unwrap();
    let root = catalog.path();
    let version = Version::parse(ENGINE).unwrap();
    let mirrored = b"operator engine";
    let mirrored_hash = digest(mirrored);
    let package = root.join("sha256").join(&mirrored_hash);
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("tofu"), mirrored).unwrap();
    fs::create_dir(root.join("versions")).unwrap();
    fs::write(root.join("versions").join(ENGINE), &mirrored_hash).unwrap();
    assert!(
        OpenTofu::verify_catalog(root, &version, Some(&digest(b"attested engine"))).is_err()
    );
    assert!(OpenTofu::verify_catalog(root, &version, Some(&mirrored_hash)).is_ok());
}

#[test]
fn malformed_or_wrong_engine_output_is_not_a_zero_change_summary() {
    for output in [
        &b"{\"private\":\"only-truncated"[..],
        &br#"{"format_version":"1.2","terraform_version":"1.13.10","configuration":{},"planned_values":{}}"#[..],
        &br#"{"format_version":"1.2","terraform_version":"1.13.11","resource_changes":"private"}"#[..],
    ] {
        assert_eq!(reduce(output, ENGINE, KEY), Err(PlanError::InvalidSummary));
    }
}

#[cfg(target_os = "linux")]
async fn run_fixture(
    files: &BTreeMap<&'static str, String>,
    state: &[u8],
    engine: &Path,
) -> Result<PublicPlanSummary, PlanError> {
    let work = worker::workspace().unwrap();
    let path = work.path().to_owned();
    let pins = hashes(files);
    let state_sha256 = digest(state);
    let engine_sha256 = digest(b"fixture engine");
    let attested = attestation(&pins, &state_sha256, &engine_sha256);
    let deadline = Instant::now() + Duration::from_secs(10);
    let execution = Execution {
        engine,
        work,
        deadline,
    };
    let result = run_private(execution, &attested, files, state, SENTINEL, KEY).await;
    assert!(!path.try_exists().unwrap());
    result
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn even_attested_files_cannot_request_modules_or_move_the_http_override() {
    let mut files = fixture();
    files.insert("main.tf", "module \"data\" { source = \"./child\" }".into());
    let unavailable = Path::new("/nonexistent/tofu");
    assert_eq!(
        run_fixture(&files, STATE, unavailable).await,
        Err(PlanError::InvalidSource)
    );
    files = fixture();
    let http = files.insert("forest_override.tf", "".into()).unwrap();
    files.insert("main.tf", http);
    files.insert("providers.tf", "".into());
    assert_eq!(
        run_fixture(&files, STATE, unavailable).await,
        Err(PlanError::InvalidSource)
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_engine_probe_rejects_wrong_platform_or_oversized_output_without_private_operands() {
    let temp = tempfile::tempdir().unwrap();
    let engine = temp.path().join("tofu");
    for report in [
        "printf 'OpenTofu v1.13.10\\non linux_amd64\\n'",
        "printf 'OpenTofu v1.13.11\\non linux_arm64\\n'",
        "printf 'OpenTofu v1.13.11\\non linux_amd64\\n'; head -c 4096 /dev/zero",
    ] {
        fs::write(
            &engine,
            format!(
                "#!/bin/sh\n[ \"$1\" = version ] || exit 90\n\
                 [ ! -e ../terraform.tfstate ] && [ ! -e ../inputs/hubspot.tfvars.json ] || exit 91\n\
                 {report}\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            run_fixture(&fixture(), STATE, &engine).await,
            Err(PlanError::InvalidEngine)
        );
    }
    fs::write(
        &engine,
        "#!/bin/sh\ncase \"$1\" in\nversion) [ ! -e ../terraform.tfstate ] && \
         [ ! -e ../inputs/hubspot.tfvars.json ] && printf 'OpenTofu v1.13.11\\non linux_amd64\\n';;\n\
         init) exit 1;;\nesac\n",
    )
    .unwrap();
    assert_eq!(
        run_fixture(&fixture(), STATE, &engine).await,
        Err(PlanError::InitFailed)
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "set FOREST_TEST_OPENTOFU to OpenTofu 1.13.11"]
async fn tofu_plans_against_the_existing_snapshot_and_returns_only_opaque_changes() {
    let tofu = std::env::var_os("FOREST_TEST_OPENTOFU").unwrap();
    let engine = Path::new(&tofu);
    let result = run_fixture(&fixture(), STATE, engine).await.unwrap();
    assert_eq!(result.counts().added, 1);
    assert_eq!(result.counts().changed, 0);
    assert_eq!(result.counts().destroyed, 0);
    let rendered = serde_json::to_string(&result).unwrap();
    assert!(result.changes()[0].address().starts_with("resource#"));
    for private in [
        SENTINEL,
        "fixture-id",
        "terraform_data.new",
        "terraform_data.existing",
    ] {
        assert!(!rendered.contains(private));
    }
    assert!(matches!(
        run_fixture(&fixture(), b"invalid snapshot", engine).await,
        Err(PlanError::InitFailed | PlanError::PlanFailed)
    ));
}
