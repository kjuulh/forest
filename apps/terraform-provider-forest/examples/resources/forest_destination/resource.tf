variable "organisation" {
  type    = string
  default = "understory"
}

resource "forest_organisation_secret" "forest_runs_token" {
  name = "forest-runs-token"

  value_wo         = var.forest_runs_token
  value_wo_version = "1"
}

resource "forest_destination" "dev_ecs" {
  name        = "dev/eu-west-1/ecs"
  environment = forest_environment.dev.name
  type        = "forest/terraform@1"

  metadata = {
    aws_region   = "eu-west-1"
    aws_role_arn = "arn:aws:iam::123456789012:role/forest-deployer"

    # A reference, resolved by Forest for each release and passed to
    # Terraform as TF_VAR_forest_token. The value never enters this state.
    forest_token = "secret://${var.organisation}/${forest_organisation_secret.forest_runs_token.name}"
  }

  # Write-only: sent to Forest, never stored in state. Bump the version to
  # send new values. Prefer a secret reference for new credentials.
  sensitive_metadata = {
    provider_token = var.provider_token
  }
  sensitive_metadata_version = "1"
}
