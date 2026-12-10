---
type: Decision
title: Terraform provider for Forest
description: Forest's own configuration (environments, destinations, triggers, pipelines, policies, members, secrets) is managed as code through an in-repo Terraform provider over the gRPC API.
resource: https://github.com/understory-io/forest/tree/main/apps/terraform-provider-forest/internal/provider
tags: [terraform, provider, configuration-as-code]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-02T16:30:00Z }
sources:
  - id: framework
    title: Terraform Plugin Framework
    resource: https://developer.hashicorp.com/terraform/plugin/framework
  - id: write-only
    title: Terraform write-only arguments
    resource: https://developer.hashicorp.com/terraform/plugin/framework/resources/write-only-arguments
---

**An organisation's Forest setup is managed as code, by a Terraform provider that lives in this repository and talks to forest-server's gRPC API, the same API the CLI and Forage use.** Understory's own setup lives in `understory-io/infrastructure-forest`. Requested by Kasper, 2 December 2026.

## Decision

- **Where and in what.**
  - The provider lives in `apps/terraform-provider-forest`.
  - It is written in Go on the Terraform Plugin Framework[^framework], the standard for providers. Rust provider libraries are not mature enough.
  - Its client is generated from this repository's protos, so the provider and the server cannot drift apart unnoticed.
- **Auth.**
  - `server` and `token`, also readable from `FOREST_SERVER` / `FOREST_TOKEN`.
  - The token is normally an organisation app token, scoped to one organisation, so a plan or apply can never touch another org.
  - `forest_organisation_member` needs an organisation admin's user token, because forest-server refuses member changes from app tokens.
- **Resources.** Each maps to an existing RPC family:

  | Resource | Identity | Notes |
  |---|---|---|
  | `forest_environment` | org + name | |
  | `forest_destination` | org + name | `metadata` is plain. `sensitive_metadata` is **write-only**[^write-only]: never read back into state, and re-sent when `sensitive_metadata_version` changes |
  | `forest_trigger` | org + project + name | |
  | `forest_release_pipeline` | org + project + name | |
  | `forest_policy` | org + project + name | |
  | `forest_org_rule_set` | org + name | |
  | `forest_organisation_member` | org + username | Role `admin`/`member` |
  | `forest_organisation_secret` | org + name | `value_wo` is write-only and re-sent when `value_wo_version` changes; state holds the version and metadata only |

  Every resource supports `terraform import`, so existing configuration is adopted rather than recreated.
- **Opaque structures are JSON.** Pipeline stages, policy configs and rule-set specs are protobuf-JSON strings, written with `jsonencode`. The provider compares them by meaning (stages sorted by id), so formatting is never reported as drift.
- **Deletes are idempotent.** A delete of something already removed outside Terraform succeeds. forest-server answers that with `Internal` rather than `NotFound`, so the provider checks existence before reporting an error.
- **Secrets never enter state.** Values go through write-only arguments only. Plans show a version bump, not a value.
- **Distribution.**
  - forest-server's image ships the provider, built from the same commit, in a filesystem mirror (`FOREST_TERRAFORM_BUNDLED_PROVIDERS`). A `forest/terraform@1` run installs `registry.terraform.io/understory-io/forest` from there and everything else as before. So an organisation's Forest configuration deploys through Forest itself, with Forest-held state and the usual plan approval; Understory's does (`infrastructure-forest`).
  - A `terraform-provider-forest/v*` tag builds release archives in the registry layout, with `SHA256SUMS`, attached to a GitHub release, for running it elsewhere. Publishing to a registry is a later step.
- **Presets over per-project resources.** Shared triggers, pipelines and policies are managed as organisation rule sets selected by project tags (/decisions/org-presets.md). Per-project resources remain for exceptions.
- **Tests.** Acceptance tests (`mise run acc`) run against a throwaway forest-server built from the same checkout, and pass on both Terraform and OpenTofu.

## Consequences

- Changes to Forest's configuration get reviewed plans, history and drift detection, like other Understory infrastructure.
- The provider becomes a client to keep in step with the protos. Its acceptance tests run against a real forest-server.
- Event sinks are covered by `forest_event_sink` since Forest owns their definitions ([Event sinks are owned by Forest](/decisions/event-sinks-in-forest.md)). Other Forage-owned integrations (Slack, webhooks) have no API yet, so they aren't covered.
- Forest manages its own configuration, so a bad apply can break the deploy path it runs on. The destination that runs it is created by hand and left out of the configuration, and the pipeline waits for a reviewed plan.
- A trigger or policy can be re-created under a deleted one's name: the aggregate starts a new one with a new id. Earlier, the name stayed reserved and a Terraform replace failed.
