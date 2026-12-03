package provider

import (
	"context"
	"fmt"
	"regexp"
	"testing"

	"github.com/hashicorp/go-version"
	"github.com/hashicorp/terraform-plugin-testing/helper/resource"
	"github.com/hashicorp/terraform-plugin-testing/tfversion"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

var writeOnly = []tfversion.TerraformVersionCheck{tfversion.SkipBelow(version.Must(version.NewVersion("1.11.0")))}

func TestAccEnvironment(t *testing.T) {
	f := accPreCheck(t)
	name := accName("env")
	cfg := func(desc string) string {
		return fmt.Sprintf(`
resource "forest_environment" "e" {
  name        = %q
  description = %q
  sort_order  = 3
}`, name, desc)
	}
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: accProviders,
		Steps: []resource.TestStep{
			{
				Config: cfg("first"),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("forest_environment.e", "organisation", f.Organisation),
					resource.TestCheckResourceAttr("forest_environment.e", "description", "first"),
					resource.TestCheckResourceAttrSet("forest_environment.e", "id"),
				),
			},
			{Config: cfg("second"), Check: resource.TestCheckResourceAttr("forest_environment.e", "description", "second")},
			{
				ResourceName:      "forest_environment.e",
				ImportState:       true,
				ImportStateId:     f.Organisation + "/" + name,
				ImportStateVerify: true,
			},
			{
				PreConfig: func() {
					c := adminClient(t)
					cctx, cancel := c.call(context.Background())
					defer cancel()
					env, err := c.Environments.GetEnvironment(cctx, &forestv1.GetEnvironmentRequest{
						Identifier: &forestv1.GetEnvironmentRequest_Lookup{Lookup: &forestv1.EnvironmentLookup{Organisation: f.Organisation, Name: name}},
					})
					if err != nil {
						t.Fatal(err)
					}
					drifted := "changed outside terraform"
					if _, err := c.Environments.UpdateEnvironment(cctx, &forestv1.UpdateEnvironmentRequest{Id: env.GetEnvironment().GetId(), Description: &drifted}); err != nil {
						t.Fatal(err)
					}
				},
				Config:             cfg("second"),
				PlanOnly:           true,
				ExpectNonEmptyPlan: true,
			},
		},
	})
}

func TestAccDestinationKeepsSensitiveMetadataOutOfState(t *testing.T) {
	f := accPreCheck(t)
	env, name := accName("env"), accName("dev/eu-west-1/dest")
	const secret = "AKIA-DO-NOT-STORE-1234"
	cfg := func(plainValue, version string) string {
		return fmt.Sprintf(`
resource "forest_environment" "e" { name = %q }

resource "forest_destination" "d" {
  name        = %q
  environment = forest_environment.e.name
  type        = "forest/noop@1"
  metadata    = { region = %q }
  sensitive_metadata         = { access_key = %q }
  sensitive_metadata_version = %q
}`, env, name, plainValue, secret, version)
	}
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: accProviders,
		TerraformVersionChecks:   writeOnly,
		Steps: []resource.TestStep{
			{
				Config: cfg("eu-west-1", "1"),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("forest_destination.d", "metadata.region", "eu-west-1"),
					resource.TestCheckResourceAttr("forest_destination.d", "sensitive_keys.#", "1"),
					resource.TestCheckResourceAttr("forest_destination.d", "sensitive_keys.0", "access_key"),
					resource.TestCheckNoResourceAttr("forest_destination.d", "sensitive_metadata"),
					stateNeverContains(secret),
				),
			},
			{
				Config: cfg("eu-north-1", "1"),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("forest_destination.d", "metadata.region", "eu-north-1"),
					resource.TestCheckResourceAttr("forest_destination.d", "sensitive_keys.0", "access_key"),
					stateNeverContains(secret),
				),
			},
			{
				ResourceName:                         "forest_destination.d",
				ImportState:                          true,
				ImportStateId:                        f.Organisation + "/" + name,
				ImportStateVerify:                    true,
				ImportStateVerifyIgnore:              []string{"sensitive_metadata_version"},
				ImportStateVerifyIdentifierAttribute: "name",
			},
		},
	})
}

func TestAccTriggerPipelineAndPolicy(t *testing.T) {
	f := accPreCheck(t)
	env := accName("env")
	cfg := func(branch string, soakSeconds int, enabled bool) string {
		return fmt.Sprintf(`
resource "forest_environment" "e" { name = %q }

resource "forest_trigger" "t" {
  project             = %q
  name                = "main"
  branch_pattern      = %q
  target_environments = [forest_environment.e.name]
  use_pipeline        = true
}

resource "forest_release_pipeline" "p" {
  project = %q
  name    = "dev-then-prod"
  enabled = %t
  stages = jsonencode([
    { id = "dev", deploy = { environment = forest_environment.e.name } },
    { id = "wait", depends_on = ["dev"], wait = { duration_seconds = 60 } },
  ])
}

resource "forest_policy" "soak" {
  project = %q
  name    = "tf-soak"
  type    = "soak_time"
  config  = jsonencode({
    source_environment = forest_environment.e.name
    target_environment = "prod"
    duration_seconds   = %d
  })
}`, env, f.Project, branch, f.Project, enabled, f.Project, soakSeconds)
	}
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: accProviders,
		Steps: []resource.TestStep{
			{
				Config: cfg("^main$", 3600, true),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("forest_trigger.t", "branch_pattern", "^main$"),
					resource.TestCheckResourceAttr("forest_trigger.t", "use_pipeline", "true"),
					resource.TestCheckResourceAttr("forest_release_pipeline.p", "enabled", "true"),
					resource.TestCheckResourceAttr("forest_policy.soak", "type", "soak_time"),
				),
			},
			{
				Config: cfg("^release/", 7200, false),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("forest_trigger.t", "branch_pattern", "^release/"),
					resource.TestCheckResourceAttr("forest_release_pipeline.p", "enabled", "false"),
				),
			},
			{ResourceName: "forest_trigger.t", ImportState: true, ImportStateId: f.Organisation + "/" + f.Project + "/main", ImportStateVerify: true, ImportStateVerifyIdentifierAttribute: "name"},
			{ResourceName: "forest_release_pipeline.p", ImportState: true, ImportStateId: f.Organisation + "/" + f.Project + "/dev-then-prod", ImportStateVerify: true, ImportStateVerifyIgnore: []string{"stages"}, ImportStateVerifyIdentifierAttribute: "name"},
			{ResourceName: "forest_policy.soak", ImportState: true, ImportStateId: f.Organisation + "/" + f.Project + "/tf-soak", ImportStateVerify: true, ImportStateVerifyIgnore: []string{"config"}, ImportStateVerifyIdentifierAttribute: "name"},
			{
				PreConfig: func() {
					c := adminClient(t)
					cctx, cancel := c.call(context.Background())
					defer cancel()
					if _, err := c.Triggers.DeleteTrigger(cctx, &forestv1.DeleteTriggerRequest{
						Project: &forestv1.Project{Organisation: f.Organisation, Project: f.Project}, Name: "main",
					}); err != nil {
						t.Fatal(err)
					}
				},
				Config:             cfg("^release/", 7200, false),
				PlanOnly:           true,
				ExpectNonEmptyPlan: true,
			},
		},
	})
}

func TestAccOrgRuleSet(t *testing.T) {
	f := accPreCheck(t)
	name := accName("rules")
	cfg := func(project string) string {
		return fmt.Sprintf(`
resource "forest_org_rule_set" "r" {
  name = %q
  spec = jsonencode({
    selector = { include_projects = [%q] }
    policies = [{
      name        = "org-soak"
      enabled     = true
      policy_type = "POLICY_TYPE_SOAK_TIME"
      soak_time   = { source_environment = "dev", target_environment = "prod", duration_seconds = 600 }
    }]
  })
}`, name, project)
	}
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: accProviders,
		Steps: []resource.TestStep{
			{Config: cfg(f.Project), Check: resource.TestCheckResourceAttr("forest_org_rule_set.r", "enabled", "true")},
			{Config: cfg("another-project"), Check: resource.TestCheckResourceAttrSet("forest_org_rule_set.r", "spec")},
			{ResourceName: "forest_org_rule_set.r", ImportState: true, ImportStateId: f.Organisation + "/" + name, ImportStateVerify: true, ImportStateVerifyIgnore: []string{"spec"}, ImportStateVerifyIdentifierAttribute: "name"},
		},
	})
}

func TestAccOrganisationMember(t *testing.T) {
	f := accPreCheck(t)
	t.Setenv("FOREST_TOKEN", f.userToken)
	cfg := func(role string) string {
		return fmt.Sprintf(`
resource "forest_organisation_member" "m" {
  username = %q
  role     = %q
}`, f.OtherUser, role)
	}
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: accProviders,
		Steps: []resource.TestStep{
			{Config: cfg("member"), Check: resource.TestCheckResourceAttrSet("forest_organisation_member.m", "user_id")},
			{Config: cfg("admin"), Check: resource.TestCheckResourceAttr("forest_organisation_member.m", "role", "admin")},
			{ResourceName: "forest_organisation_member.m", ImportState: true, ImportStateId: f.Organisation + "/" + f.OtherUser, ImportStateVerify: true, ImportStateVerifyIdentifierAttribute: "username"},
		},
	})
}

func TestAccOrganisationSecretNeverStoresItsValue(t *testing.T) {
	f := accPreCheck(t)
	name := accName("TOKEN")
	cfg := func(value, version string) string {
		return fmt.Sprintf(`
resource "forest_organisation_secret" "s" {
  name             = %q
  value_wo         = %q
  value_wo_version = %q
}`, name, value, version)
	}
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: accProviders,
		TerraformVersionChecks:   writeOnly,
		Steps: []resource.TestStep{
			{
				Config: cfg("first-secret-value", "1"),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("forest_organisation_secret.s", "version", "1"),
					resource.TestCheckNoResourceAttr("forest_organisation_secret.s", "value_wo"),
					stateNeverContains("first-secret-value"),
				),
			},
			{
				Config: cfg("second-secret-value", "1"),
				Check:  resource.TestCheckResourceAttr("forest_organisation_secret.s", "version", "1"),
			},
			{
				Config: cfg("second-secret-value", "2"),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("forest_organisation_secret.s", "version", "2"),
					stateNeverContains("second-secret-value"),
				),
			},
			{
				ResourceName:                         "forest_organisation_secret.s",
				ImportState:                          true,
				ImportStateId:                        f.Organisation + "/" + name,
				ImportStateVerify:                    true,
				ImportStateVerifyIgnore:              []string{"value_wo_version"},
				ImportStateVerifyIdentifierAttribute: "name",
			},
		},
	})
}

func TestAccOrganisationSecretSettingsAndPolicy(t *testing.T) {
	accPreCheck(t)
	name := accName("POLICY")
	cfg := func(extra string) string {
		return fmt.Sprintf(`
resource "forest_organisation_secret" "s" {
  name             = %q
  value_wo         = "policy-secret-value"
  value_wo_version = "1"
%s
}`, name, extra)
	}
	const sk = "forest_organisation_secret.s"
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: accProviders,
		TerraformVersionChecks:   writeOnly,
		Steps: []resource.TestStep{
			{
				Config: cfg(`
  description       = "Dash0 ingest"
  rotate_after_days = 90
  use_policy        = ["destination:prod-*", "integration:abc"]`),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr(sk, "description", "Dash0 ingest"),
					resource.TestCheckResourceAttr(sk, "rotate_after_days", "90"),
					resource.TestCheckResourceAttr(sk, "rotation_due", "false"),
					resource.TestCheckResourceAttr(sk, "use_policy.#", "2"),
					resource.TestCheckTypeSetElemAttr(sk, "use_policy.*", "destination:prod-*"),
					resource.TestCheckResourceAttr(sk, "used_by.#", "0"),
					resource.TestCheckResourceAttr(sk, "version", "1"),
					stateNeverContains("policy-secret-value"),
				),
			},
			{
				Config: cfg(`
  use_policy = ["project:api"]`),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr(sk, "description", ""),
					resource.TestCheckResourceAttr(sk, "rotate_after_days", "0"),
					resource.TestCheckResourceAttr(sk, "use_policy.#", "1"),
					resource.TestCheckResourceAttr(sk, "version", "1"),
				),
			},
			{
				Config: cfg(""),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr(sk, "use_policy.#", "1"),
					resource.TestCheckTypeSetElemAttr(sk, "use_policy.*", "project:api"),
				),
			},
			{
				Config: cfg(`
  use_policy = []`),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr(sk, "use_policy.#", "0"),
					resource.TestCheckResourceAttr(sk, "version", "1"),
				),
			},
		},
	})
}

func TestAccOrganisationDataSource(t *testing.T) {
	f := accPreCheck(t)
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: accProviders,
		Steps: []resource.TestStep{{
			Config: fmt.Sprintf(`data "forest_organisation" "o" { name = %q }`, f.Organisation),
			Check:  resource.TestCheckResourceAttrSet("data.forest_organisation.o", "id"),
		}},
	})
}

func TestAccEventSink(t *testing.T) {
	f := accPreCheck(t)
	secret := accName("dash0-ingest")
	name := accName("dash0")
	cfg := func(environments, enabled, mapping string) string {
		return fmt.Sprintf(`
resource "forest_organisation_secret" "ingest" {
  name             = %q
  value_wo         = "event-sink-secret-value"
  value_wo_version = "1"
}

resource "forest_event_sink" "s" {
  name         = %q
  sink         = "dash0"
  credential   = forest_organisation_secret.ingest.name
  environments = %s
  event_types  = ["deployment.*"]
  enabled      = %s
  mapping      = <<-EOT
    %s
  EOT
}`, secret, name, environments, enabled, mapping)
	}
	const sk = "forest_event_sink.s"
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: accProviders,
		TerraformVersionChecks:   writeOnly,
		Steps: []resource.TestStep{
			{
				Config: cfg(`[]`, "true", `#{ event_name: "dash0.deployment", body: event.project }`),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttrSet(sk, "id"),
					resource.TestCheckResourceAttr(sk, "organisation", f.Organisation),
					resource.TestCheckResourceAttr(sk, "credential", secret),
					resource.TestCheckResourceAttr(sk, "projects.#", "0"),
					resource.TestCheckResourceAttr(sk, "event_types.#", "1"),
					resource.TestCheckResourceAttr(sk, "enabled", "true"),
					resource.TestCheckResourceAttr(sk, "revision", "1"),
					stateNeverContains("event-sink-secret-value"),
				),
			},
			{
				Config: cfg(`["prod", "dev"]`, "false", `#{ event_name: "dash0.deployment", body: event.project }`),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr(sk, "environments.#", "2"),
					resource.TestCheckTypeSetElemAttr(sk, "environments.*", "prod"),
					resource.TestCheckResourceAttr(sk, "enabled", "false"),
					resource.TestCheckResourceAttr(sk, "revision", "2"),
				),
			},
			{
				PreConfig: func() {
					c := adminClient(t)
					cctx, cancel := c.call(context.Background())
					defer cancel()
					drifted := "#{ body: \"changed outside terraform\" }"
					if _, err := c.EventSinks.UpdateEventSink(cctx, &forestv1.UpdateEventSinkRequest{
						Organisation: f.Organisation, Name: name, Mapping: &drifted,
					}); err != nil {
						t.Fatal(err)
					}
				},
				Config:             cfg(`["prod", "dev"]`, "false", `#{ event_name: "dash0.deployment", body: event.project }`),
				PlanOnly:           true,
				ExpectNonEmptyPlan: true,
			},
			{
				Config: cfg(`["prod", "dev"]`, "false", `#{ event_name: "dash0.deployment", body: event.project }`),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr(sk, "mapping", "#{ event_name: \"dash0.deployment\", body: event.project }\n"),
					resource.TestCheckResourceAttr(sk, "revision", "4"),
				),
			},
			{
				Config:      cfg(`["prod", "dev"]`, "false", `#{ body: `),
				ExpectError: regexp.MustCompile(`mapping does not compile`),
			},
			{
				ResourceName:                         sk,
				ImportState:                          true,
				ImportStateId:                        f.Organisation + "/" + name,
				ImportStateVerify:                    true,
				ImportStateVerifyIdentifierAttribute: "name",
			},
		},
	})
}

func TestAccEventSinkRefusesACredentialThatIsNotASecret(t *testing.T) {
	accPreCheck(t)
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: accProviders,
		Steps: []resource.TestStep{
			{
				Config: fmt.Sprintf(`
resource "forest_event_sink" "s" {
  name       = %q
  sink       = "dash0"
  credential = "no-such-secret"
  mapping    = "#{}"
}`, accName("dash0")),
				ExpectError: regexp.MustCompile(`not a secret of organisation`),
			},
		},
	})
}
