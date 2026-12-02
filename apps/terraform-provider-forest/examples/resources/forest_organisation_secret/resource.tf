resource "forest_organisation_secret" "dash0" {
  name = "dash0-ingest"

  # Write-only: never stored in state. Bump the version to send a new value.
  value_wo         = var.dash0_ingest_token
  value_wo_version = "1"
}
