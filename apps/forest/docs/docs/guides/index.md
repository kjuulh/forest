# Guides

How-to guides: steps to reach a specific goal, for when you already know what you want to do.

- [Authoring Components](authoring-components.md) — Build, test, and publish your own components
- [Flux v2 Destination Setup](flux-destination.md) — Deploy to Kubernetes through a Git repository that Flux watches
- [CUE Configuration](cue-configuration.md) — Understand Forest's CUE-based configuration model
- [CI/CD Integration](ci-cd.md) — Integrate Forest into your CI/CD pipeline
- [Manage Organisation Secrets](organisation-secrets.md) — Add, replace and delete the write-only credentials integrations use
- [Move Destination Credentials into Secrets](move-destination-secrets.md) — Replace sensitive destination metadata with references to organisation secrets, then rotate
- [Send Deployment Events to Dash0](integration-event-sinks.md) — Mark rollouts on Dash0 dashboards with an event sink integration
- [Operate Organisation Secrets](operate-organisation-secrets.md) — Key providers, rotation and the incident runbook, for server operators
- [Manage Forest with Terraform](manage-forest-with-terraform.md) — Environments, destinations, pipelines, policies, members and secrets as code
- [Adopting Existing Infrastructure](terraform-adoption.md) — Move resources another Terraform state owns under a component, in configuration
- [Lock Terraform providers](lock-terraform-providers.md) — Commit a lock file, upgrade a provider, and require the lock on a destination
- [Mirror private Terraform modules](mirror-terraform-modules.md) — Install reviewed module commits on an embedded worker without giving Terraform GitHub credentials
