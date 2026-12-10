# terraform-provider-forest

Lets a team manage its Forest organisation as reviewed code instead of CLI commands and UI clicks. Environments, destinations, release triggers, pipelines, policies, rule sets, members, secrets and event sinks get plans, history and drift detection like the rest of your infrastructure. **Secret values are write-only: they are sent to Forest and never stored in Terraform state.**

## Try it against your own build

Prerequisites: [mise](https://mise.jdx.dev), and Terraform 1.11+ or OpenTofu 1.11+.

```sh
cd apps/terraform-provider-forest
mise run build                     # writes ./terraform-provider-forest
```

Point Terraform at that build instead of a registry, in `~/.terraformrc`:

```hcl
provider_installation {
  dev_overrides {
    "understory-io/forest" = "/absolute/path/to/apps/terraform-provider-forest"
  }
  direct {}
}
```

Then, in a directory with a configuration such as [`examples/resources/forest_environment/resource.tf`](examples/resources/forest_environment/resource.tf) and the provider block from [`examples/provider/provider.tf`](examples/provider/provider.tf):

```sh
export FOREST_SERVER=https://api.forest.understory.sh
export FOREST_TOKEN=...            # an organisation app token, from the environment, never committed
terraform plan
```

With `dev_overrides`, skip `terraform init`. Terraform prints a warning that the provider is overridden, then the plan.

## Using it

- Resource reference, with import ID formats: [`docs/`](docs/index.md)
- How-to: [Manage Forest with Terraform](../forest/docs/docs/guides/manage-forest-with-terraform.md)
- Why it exists and what it covers: [`docs/decisions/terraform-provider.md`](../../docs/decisions/terraform-provider.md)

## Develop

| Purpose | Command |
|---|---|
| Unit tests | `mise run test` |
| Acceptance tests against a throwaway forest-server built from this checkout (needs the local Postgres, NATS and MinIO stack and its env, as forest-server's own tests do) | `mise run acc` |
| Regenerate the gRPC client after a proto change | `mise run generate` |
| Regenerate `docs/` from the schema, `templates/` and `examples/` | `mise run docs` |

The client in `internal/forestpb` is generated from `apps/forest/interface/proto`, so a proto change needs `mise run generate` in the same change.
