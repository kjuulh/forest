resource "forest_policy" "soak" {
  project = "understory-agent"
  name    = "soak-before-prod"
  type    = "soak_time"
  config = jsonencode({
    source_environment = "dev"
    target_environment = "prod"
    duration_seconds   = 3600
  })
}
