# Manage Forest with Terraform

How to manage an organisation's Forest setup with the Forest Terraform provider: environments, destinations, triggers, release pipelines, policies, organisation rule sets, members and secrets. The provider lives in [`apps/terraform-provider-forest`](https://github.com/understory-io/forest/tree/main/apps/terraform-provider-forest). Its [registry-style docs](https://github.com/understory-io/forest/tree/main/apps/terraform-provider-forest/docs) list every argument and import ID.

You need Terraform 1.11+ or OpenTofu 1.11+, because secret values use write-only arguments.

## 1. Get a token

Create an **app** in your organisation with `forest` or the Forest UI, then an app token for it. An app token is scoped to one organisation, so a plan can never change another. Keep it in your CI's secret store and pass it as `FOREST_TOKEN`; never commit it.

Managing members (`forest_organisation_member`) needs an organisation admin's user token instead, because member changes are refused for app tokens.

## 2. Configure the provider

```hcl
terraform {
  required_providers {
    forest = { source = "understory-io/forest" }
  }
}

provider "forest" {
  server       = "https://api.forest.understory.sh" # or FOREST_SERVER
  organisation = "understory"                       # resources may override
}
```

Until the provider is in a registry, install a release build into a filesystem mirror, or use `dev_overrides` with a local build (see the provider's README). Inside a Forest terraform destination it is already installed (see [Run it through Forest](#run-it-through-forest)).

## 3. Adopt what already exists

Import existing configuration rather than recreating it. Each resource page gives its import ID; most are `<organisation>/<name>` or `<organisation>/<project>/<name>`:

```hcl
import {
  to = forest_environment.dev
  id = "understory/dev"
}

resource "forest_environment" "dev" {
  name = "dev"
}
```

`terraform plan` should show no changes once the configuration matches. Pipeline stages, policy configs and rule-set specs are JSON (write them with `jsonencode`). The provider compares them by meaning, so formatting and field order don't show up as changes.

## 4. Secrets

```hcl
resource "forest_organisation_secret" "dash0" {
  name             = "dash0-ingest"
  value_wo         = var.dash0_ingest_token
  value_wo_version = "1"
}
```

- Since v0.3.21, `description`, `rotate_after_days` and `use_policy` (a set of selectors such as `destination:prod-*`) are managed like any other attribute, and `used_by`, `rotation_due` and `latest_version_disabled` are read back. `use_policy = []` allows any use in the organisation. Leaving `use_policy` out means Terraform doesn't manage it: it keeps whatever Forest has and never resets it.
- `value_wo` is sent to Forest and never stored in state. Terraform can't tell whether a write-only value changed, so **bump `value_wo_version` to send a new value**.
- An imported secret keeps the value it has in Forest until you bump the version.
- `forest_destination.sensitive_metadata` works the same way, with `sensitive_metadata_version`.

### Secret references in destinations

Since v0.3.20, a destination refers to a secret instead of holding its value. Put the reference in `metadata`, not `sensitive_metadata`: it is only a name, and in `metadata` Terraform tracks it for drift.

```hcl
resource "forest_organisation_secret" "forest_runs_token" {
  name             = "forest-runs-token"
  value_wo         = var.forest_runs_token
  value_wo_version = "1"
}

resource "forest_destination" "prod_infra" {
  name        = "prod/infra"
  environment = forest_environment.prod.name
  type        = "forest/terraform@1"
  metadata = {
    forest_token = "secret://understory/${forest_organisation_secret.forest_runs_token.name}"
  }
}
```

Referring to the secret resource orders the two, so the secret exists before the destination uses it. Forest resolves the reference for each release; the value is in neither this configuration's state nor the destination. Rotating is one step: bump `value_wo_version` with the new value, and the next release uses it.

To move a key from `sensitive_metadata` to a reference, first move the value on the server ([Move Destination Credentials into Secrets](move-destination-secrets.md)), then change the configuration as above and remove the key from `sensitive_metadata` before the next apply.

## Share triggers, pipelines and policies with presets

Manage the shared ways of shipping, not each project's copy. A [preset](../concepts/presets.md) (`forest_org_rule_set`) gives every project carrying its tags the same triggers, pipelines and policies, and a project can still override any of them:

```hcl
resource "forest_org_rule_set" "data_service" {
  name = "data-service"
  spec = jsonencode({
    selector = { tags = ["data-service"] }
    triggers = [{
      name                = "deploy-main-via-pipeline"
      enabled             = true
      branch_pattern      = "^main$"
      source_type_pattern = "^ci$"
      use_pipeline        = true
    }]
    release_pipelines = [{
      name    = "dev-then-prod"
      enabled = true
      stages = [
        { id = "deploy-dev", deploy = { environment = "data-dev" } },
        { id = "deploy-prod", depends_on = ["deploy-dev"], deploy = { environment = "data-prod" } },
      ]
    }]
  })
}
```

After v0.3.21 a plan stage, in a preset or a `forest_release_pipeline`, can name who is told when it waits for approval: `{ id = "plan-prod", plan = { environment = "data-prod", approvers = ["kjuulh", "admins"] } }`. An `external_approval` policy's `config` takes `approvers` the same way. Each name must be a member of the organisation, or `admins`, or the apply fails, including after someone named has left the organisation, until their name is removed; any member can still approve ([Approvers](../concepts/pipelines.md#approvers)).

Keep `forest_trigger`, `forest_release_pipeline` and `forest_policy` for the rare project that needs something no preset offers. A project's own resource with a preset's name wins over the preset.

## Run it through Forest

The configuration can deploy like any other Terraform project, through a `forest/terraform@1` destination: Forest plans it, waits for approval if the pipeline says so, applies it, and keeps its state. forest-server's image ships the provider (`registry.terraform.io/understory-io/forest`, version `0.1.0`) in a filesystem mirror, so a run installs it without a registry. Pin that source and version:

```hcl
terraform {
  backend "http" {}
  required_providers {
    forest = { source = "registry.terraform.io/understory-io/forest", version = "0.1.0" }
  }
}

variable "forest_token" {
  type      = string
  sensitive = true
}

provider "forest" {
  server       = "https://api.forest.understory.sh"
  organisation = "understory"
  token        = var.forest_token
}
```

The destination forwards its metadata as `TF_VAR_*`. Store the app token as an organisation secret and set the destination's metadata `forest_token = secret://<organisation>/<secret>` (since v0.3.20; older servers need it as sensitive metadata); it never reaches the repository or the state. Don't commit `.terraform.lock.hcl` for this provider: each server build ships its own binary, and a lock file from another build would refuse it.

Create that destination by hand rather than in the same configuration, so an apply can't remove the destination it runs on.

## Things to know

- **Replacing a trigger or policy under the same name** needs forest-server v0.3.20 or later. Older servers keep a deleted trigger's or policy's name reserved, so the re-create fails.
- **Removing plain metadata from a destination that has sensitive metadata** needs `sensitive_metadata` declared, so the provider can send the full set. Otherwise the plan errors rather than silently dropping the sensitive values.
- **Triggers can't drop all their targets.** Forest keeps the previous targets when an update sends none; delete the trigger instead.
- **Event sinks** are managed with `forest_event_sink` after v0.3.21 ([Send deployment events to Dash0](integration-event-sinks.md#or-manage-the-sink-with-terraform)). `sink` must be a kind the operator offers your organisation; Forest can only check its form, so a wrong kind shows up as unavailable on the sink's page rather than failing the plan. Other integrations (Slack, webhooks) are configured in the Forest UI.
