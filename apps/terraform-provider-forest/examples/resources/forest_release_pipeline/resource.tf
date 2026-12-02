resource "forest_release_pipeline" "dev_then_prod" {
  project = "understory-agent"
  name    = "dev-then-prod"
  stages = jsonencode([
    { id = "deploy-dev", deploy = { environment = "dev" } },
    { id = "deploy-prod", depends_on = ["deploy-dev"], deploy = { environment = "prod" } },
  ])
}
