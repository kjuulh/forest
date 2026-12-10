resource "forest_organisation_secret" "dash0" {
  name = "dash0-ingest"

  # Write-only: never stored in state. Bump the version to send a new value.
  value_wo         = var.dash0_ingest_token
  value_wo_version = "1"

  description       = "Dash0 ingest token for deployment markers"
  rotate_after_days = 90

  # Only these may resolve the secret; every other use fails closed.
  # Leave it out to allow any destination or integration in the organisation.
  use_policy = ["destination:prod-*", "environment:production"]
}
