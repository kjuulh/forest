package provider

import (
	"reflect"
	"strings"
	"testing"

	"github.com/hashicorp/terraform-plugin-framework/types"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

func TestDestinationTypeRoundTrips(t *testing.T) {
	dt, err := parseDestinationType("forest/terraform@1")
	if err != nil {
		t.Fatal(err)
	}
	if got := formatDestinationType(dt); got != "forest/terraform@1" {
		t.Fatalf("got %q", got)
	}
	for _, bad := range []string{"terraform@1", "forest/terraform", "forest/terraform@x", "a/b/c@1"} {
		if _, err := parseDestinationType(bad); err == nil {
			t.Errorf("%q should be rejected", bad)
		}
	}
}

func TestSensitiveMetadataIsMergedAndItsKeysMarked(t *testing.T) {
	all, keys, err := mergedMetadata(map[string]string{"region": "eu"}, map[string]string{"secret": "s", "key": "k"})
	if err != nil {
		t.Fatal(err)
	}
	if len(all) != 3 || !reflect.DeepEqual(keys, []string{"key", "secret"}) {
		t.Fatalf("all=%v keys=%v", all, keys)
	}
}

func TestAKeyCannotBeBothPlainAndSensitive(t *testing.T) {
	if _, _, err := mergedMetadata(map[string]string{"k": "a"}, map[string]string{"k": "b"}); err == nil {
		t.Fatal("expected an error")
	}
}

func TestReadKeepsOnlyPlainMetadata(t *testing.T) {
	got := plainMetadata(map[string]string{"region": "eu", "key": "server-should-omit-anyway"}, []string{"key"})
	if !reflect.DeepEqual(got, map[string]string{"region": "eu"}) {
		t.Fatalf("got %v", got)
	}
}

func TestRemovedKeys(t *testing.T) {
	got := removedKeys(map[string]string{"a": "1", "b": "2"}, map[string]string{"a": "1"})
	if !reflect.DeepEqual(got, []string{"b"}) {
		t.Fatalf("got %v", got)
	}
}

func TestImportIDs(t *testing.T) {
	if parts, err := splitID("acme/svc/main", 3, "o/p/n"); err != nil || parts[2] != "main" {
		t.Fatalf("parts=%v err=%v", parts, err)
	}
	if parts, err := splitID("understory/dev/eu-west-1/ecs", 2, "o/n"); err != nil || parts[1] != "dev/eu-west-1/ecs" {
		t.Fatalf("a destination name with slashes must survive import: parts=%v err=%v", parts, err)
	}
	for _, bad := range []string{"acme/svc", "acme//main", "/svc/main", "acme/svc/"} {
		if _, err := splitID(bad, 3, "o/p/n"); err == nil {
			t.Errorf("%q should be rejected", bad)
		}
	}
}

func TestServerURLs(t *testing.T) {
	cases := map[string]string{
		"https://api.forest.understory.sh": "api.forest.understory.sh:443",
		"http://127.0.0.1:4040":            "127.0.0.1:4040",
	}
	for in, want := range cases {
		got, _, err := dialTarget(in)
		if err != nil || got != want {
			t.Errorf("%s: got %q err %v", in, got, err)
		}
	}
	for _, bad := range []string{"api.forest.understory.sh", "grpc://x", ""} {
		if _, _, err := dialTarget(bad); err == nil {
			t.Errorf("%q should be rejected", bad)
		}
	}
}

func TestStagesThatMeanTheSameAreNotDrift(t *testing.T) {
	configured := `[ {"id":"dev","deploy":{"environment":"dev"}}, {"id":"prod","depends_on":["dev"],"deploy":{"environment":"prod"}} ]`
	server, err := canonicalStages(`[{"deploy":{"environment":"dev"},"id":"dev"},{"dependsOn":["dev"],"id":"prod","deploy":{"environment":"prod"}}]`)
	if err != nil {
		t.Fatal(err)
	}
	if got := keepEquivalent(types.StringValue(configured), server, canonicalStages); got.ValueString() != configured {
		t.Fatalf("equivalent stages reported as drift: %s", got.ValueString())
	}
	changed, _ := canonicalStages(`[{"id":"dev","deploy":{"environment":"staging"}}]`)
	if got := keepEquivalent(types.StringValue(configured), changed, canonicalStages); got.ValueString() != changed {
		t.Fatal("a real change must surface as the server's value")
	}
}

func TestPolicyConfigIsTypedByPolicyType(t *testing.T) {
	if _, err := policyConfig("soak_time", `{"source_environment":"dev","duration_seconds":60}`); err != nil {
		t.Fatal(err)
	}
	if _, err := policyConfig("soak_time", `{"branch_pattern":"x"}`); err == nil {
		t.Fatal("a field of another policy type must be rejected")
	}
	if _, err := policyConfig("nope", `{}`); err == nil {
		t.Fatal("an unknown type must be rejected")
	}
}

func TestRuleSetSpecHoldsOnlyRules(t *testing.T) {
	if _, err := parseRuleSetSpec(`{"selector":{"include_projects":["a"]}}`); err != nil {
		t.Fatal(err)
	}
	if _, err := parseRuleSetSpec(`{"name":"x","selector":{}}`); err == nil {
		t.Fatal("name belongs on the resource, not the spec")
	}
}

func TestRuleSetSpecIgnoresStageOrder(t *testing.T) {
	written, err := canonicalRuleSetSpec(`{"release_pipelines":[{"name":"p","stages":[{"id":"deploy-dev","deploy":{"environment":"dev"}},{"id":"deploy-prod","depends_on":["deploy-dev"],"deploy":{"environment":"prod"}}]}]}`)
	if err != nil {
		t.Fatal(err)
	}
	returned, err := canonicalRuleSetSpec(`{"release_pipelines":[{"name":"p","stages":[{"id":"deploy-prod","depends_on":["deploy-dev"],"deploy":{"environment":"prod"}},{"id":"deploy-dev","deploy":{"environment":"dev"}}]}]}`)
	if err != nil {
		t.Fatal(err)
	}
	if written != returned {
		t.Fatalf("stage order changed the spec:\n%s\n%s", written, returned)
	}
}

func TestApproversAreCarriedOnPlanStagesAndApprovalPolicies(t *testing.T) {
	stages, err := canonicalStages(`[{"id":"plan-prod","plan":{"environment":"prod","approval_policies":["image-only"],"approvers":["kjuulh","admins"]}}]`)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(stages, `"approvers":["kjuulh","admins"]`) || !strings.Contains(stages, `"approval_policies":["image-only"]`) {
		t.Fatalf("plan stage lost its approvers or approval policies: %s", stages)
	}
	m, err := policyConfig("external_approval", `{"target_environment":"prod","required_approvals":1,"approvers":["kjuulh"]}`)
	if err != nil {
		t.Fatal(err)
	}
	if got := m.(*forestv1.ExternalApprovalConfig).GetApprovers(); len(got) != 1 || got[0] != "kjuulh" {
		t.Fatalf("approval policy lost its approvers: %v", got)
	}
}
