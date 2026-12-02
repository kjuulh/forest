package provider

import (
	"encoding/json"
	"fmt"
	"sort"

	"google.golang.org/protobuf/proto"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

// Pipeline stages are a JSON array of forest.v1.PipelineStage in protobuf
// JSON form, e.g. [{"id":"dev","deploy":{"environment":"dev"}}].
func parseStages(s string) ([]*forestv1.PipelineStage, error) {
	var wrapper forestv1.ReleasePipeline
	if err := jsonIn.Unmarshal([]byte(`{"stages":`+s+`}`), &wrapper); err != nil {
		return nil, fmt.Errorf("stages: %w", err)
	}
	return wrapper.GetStages(), nil
}

// stagesJSON is the canonical form: stages sorted by id, since a pipeline is
// a DAG and the server does not keep the order they were written in.
func stagesJSON(stages []*forestv1.PipelineStage) (string, error) {
	sorted := append([]*forestv1.PipelineStage{}, stages...)
	sort.SliceStable(sorted, func(i, j int) bool { return sorted[i].GetId() < sorted[j].GetId() })
	return arrayField(&forestv1.ReleasePipeline{Stages: sorted}, "stages")
}

func canonicalStages(s string) (string, error) {
	stages, err := parseStages(s)
	if err != nil {
		return "", err
	}
	return stagesJSON(stages)
}

// arrayField returns one repeated field of a message's canonical JSON, or
// "[]" when it is empty.
func arrayField(m proto.Message, field string) (string, error) {
	full, err := canonicalJSON(m)
	if err != nil {
		return "", err
	}
	var obj map[string]json.RawMessage
	if err := json.Unmarshal([]byte(full), &obj); err != nil {
		return "", err
	}
	if raw, ok := obj[field]; ok {
		return string(raw), nil
	}
	return "[]", nil
}

var policyTypes = map[string]forestv1.PolicyType{
	"soak_time":          forestv1.PolicyType_POLICY_TYPE_SOAK_TIME,
	"branch_restriction": forestv1.PolicyType_POLICY_TYPE_BRANCH_RESTRICTION,
	"external_approval":  forestv1.PolicyType_POLICY_TYPE_EXTERNAL_APPROVAL,
	"supersede_pending":  forestv1.PolicyType_POLICY_TYPE_SUPERSEDE_PENDING,
}

func policyTypeName(t forestv1.PolicyType) string {
	for name, v := range policyTypes {
		if v == t {
			return name
		}
	}
	return t.String()
}

// policyConfig parses a policy's JSON config for its type. The config is the
// type's own message, e.g. soak_time: {"source_environment":"dev",
// "target_environment":"prod","duration_seconds":3600}.
func policyConfig(policyType, s string) (proto.Message, error) {
	var m proto.Message
	switch policyType {
	case "soak_time":
		m = &forestv1.SoakTimeConfig{}
	case "branch_restriction":
		m = &forestv1.BranchRestrictionConfig{}
	case "external_approval":
		m = &forestv1.ExternalApprovalConfig{}
	case "supersede_pending":
		m = &forestv1.SupersedePendingConfig{}
	default:
		return nil, fmt.Errorf("unknown policy type %q", policyType)
	}
	if err := jsonIn.Unmarshal([]byte(s), m); err != nil {
		return nil, fmt.Errorf("config for %s: %w", policyType, err)
	}
	return m, nil
}

func canonicalPolicyConfig(policyType string) func(string) (string, error) {
	return func(s string) (string, error) {
		m, err := policyConfig(policyType, s)
		if err != nil {
			return "", err
		}
		return canonicalJSON(m)
	}
}

func policyConfigOf(p *forestv1.Policy) proto.Message {
	switch c := p.GetConfig().(type) {
	case *forestv1.Policy_SoakTime:
		return c.SoakTime
	case *forestv1.Policy_BranchRestriction:
		return c.BranchRestriction
	case *forestv1.Policy_ExternalApproval:
		return c.ExternalApproval
	case *forestv1.Policy_SupersedePending:
		return c.SupersedePending
	}
	return &forestv1.SoakTimeConfig{}
}

// A rule set's spec is the selector and rules of forest.v1.OrgRuleSet:
// {"selector": {...}, "policies": [...], "triggers": [...], "release_pipelines": [...]}.
func parseRuleSetSpec(s string) (*forestv1.OrgRuleSet, error) {
	var rs forestv1.OrgRuleSet
	if err := jsonIn.Unmarshal([]byte(s), &rs); err != nil {
		return nil, fmt.Errorf("spec: %w", err)
	}
	if rs.Organisation != "" || rs.Name != "" || rs.Enabled || rs.CreatedAt != "" || rs.UpdatedAt != "" {
		return nil, fmt.Errorf("spec holds only selector, policies, triggers and release_pipelines; set organisation, name and enabled as attributes")
	}
	return &rs, nil
}

func ruleSetSpecJSON(rs *forestv1.OrgRuleSet) (string, error) {
	pipelines := make([]*forestv1.OrgReleasePipelineRule, 0, len(rs.GetReleasePipelines()))
	for _, p := range rs.GetReleasePipelines() {
		p = proto.Clone(p).(*forestv1.OrgReleasePipelineRule)
		sort.SliceStable(p.Stages, func(i, j int) bool { return p.Stages[i].GetId() < p.Stages[j].GetId() })
		pipelines = append(pipelines, p)
	}
	return canonicalJSON(&forestv1.OrgRuleSet{
		Selector:         rs.GetSelector(),
		Policies:         rs.GetPolicies(),
		Triggers:         rs.GetTriggers(),
		ReleasePipelines: pipelines,
	})
}

func canonicalRuleSetSpec(s string) (string, error) {
	rs, err := parseRuleSetSpec(s)
	if err != nil {
		return "", err
	}
	return ruleSetSpecJSON(rs)
}
