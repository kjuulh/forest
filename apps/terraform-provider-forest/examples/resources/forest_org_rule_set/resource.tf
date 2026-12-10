resource "forest_org_rule_set" "main_only_to_prod" {
  name = "main-only-to-prod"
  spec = jsonencode({
    selector = { name_regex = ".*" }
    policies = [{
      name                = "main-only"
      enabled             = true
      policy_type         = "POLICY_TYPE_BRANCH_RESTRICTION"
      branch_restriction  = { target_environment = "prod", branch_pattern = "^main$" }
    }]
  })
}
