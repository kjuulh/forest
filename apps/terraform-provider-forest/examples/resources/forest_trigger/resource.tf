resource "forest_trigger" "main" {
  project             = "understory-agent"
  name                = "main"
  branch_pattern      = "^main$"
  target_environments = ["dev"]
  use_pipeline        = true
}
