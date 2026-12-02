resource "forest_destination" "dev_ecs" {
  name        = "dev/eu-west-1/ecs"
  environment = forest_environment.dev.name
  type        = "forest/terraform@1"

  metadata = {
    aws_region   = "eu-west-1"
    aws_role_arn = "arn:aws:iam::123456789012:role/forest-deployer"
  }

  # Write-only: sent to Forest, never stored in state. Bump the version to
  # send new values.
  sensitive_metadata = {
    provider_token = var.provider_token
  }
  sensitive_metadata_version = "1"
}
