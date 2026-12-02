# Managing Forest with the Terraform provider

The provider (`apps/terraform-provider-forest`, source `understory-io/forest`) manages an organisation's configuration as code. It covers `forest_environment`, `forest_destination`, `forest_trigger`, `forest_release_pipeline`, `forest_policy`, `forest_org_rule_set`, `forest_organisation_member`, `forest_organisation_secret`, and the `forest_organisation` data source. It is not released to a registry yet; use a local build with `dev_overrides` (provider README). forest-server after v0.3.19 ships it in its image, so a `forest/terraform@1` destination installs `registry.terraform.io/understory-io/forest` `0.1.0` with no registry; such a configuration takes its token from the destination's sensitive metadata (`TF_VAR_forest_token`) and commits no lock file for it.

- **Which to use.** If an organisation's config lives in Terraform (Understory's: `understory-io/infrastructure-forest`), change it there and not with `forest project trigger|pipeline|policy …` or `forest destination …`. A CLI change made behind Terraform's back shows up as drift and is reverted on the next apply.
- **Presets, not per-project copies.** Shared triggers, pipelines and policies belong in a `forest_org_rule_set` selected by project tags ([pipelines-and-policies.md](pipelines-and-policies.md#presets)). Use `forest_trigger`/`forest_release_pipeline`/`forest_policy` only for a project that needs something no preset offers.
- **Auth.** `FOREST_SERVER` and `FOREST_TOKEN`, normally an org app token. `forest_organisation_member` needs an admin's user token. Never print or commit a token.
- **Secrets** are write-only (`value_wo`, `sensitive_metadata`) and never stored in state; bump `value_wo_version` / `sensitive_metadata_version` to send new values. Needs Terraform 1.11+ or OpenTofu 1.11+.
- **Adopting existing config.** Use `import` blocks; IDs are `<organisation>/<name>` or `<organisation>/<project>/<name>`, and `<organisation>/<username>` for members. A plan with no changes proves the HCL matches.
- **Gotchas.**
  - Before forest-server after v0.3.19, a deleted trigger's or policy's name stays reserved, so replacing it under the same name fails.
  - Stages, policy config and rule-set specs are protobuf-JSON strings (write them with `jsonencode`), compared by meaning.
- Plans and applies change live configuration on whatever server `FOREST_SERVER` points at: confirm with the user before applying.
