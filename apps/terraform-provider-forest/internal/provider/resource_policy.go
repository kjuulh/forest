package provider

import (
	"context"
	"fmt"

	"github.com/hashicorp/terraform-plugin-framework-validators/stringvalidator"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"google.golang.org/protobuf/proto"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

type policyResource struct{ base }

type policyModel struct {
	ID           types.String `tfsdk:"id"`
	Organisation types.String `tfsdk:"organisation"`
	Project      types.String `tfsdk:"project"`
	Name         types.String `tfsdk:"name"`
	Enabled      types.Bool   `tfsdk:"enabled"`
	Type         types.String `tfsdk:"type"`
	Config       types.String `tfsdk:"config"`
}

func newPolicyResource() resource.Resource { return &policyResource{} }

func (r *policyResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_policy"
}

func (r *policyResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	attrs := projectAttributes()
	attrs["type"] = schema.StringAttribute{
		Required:      true,
		PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()},
		Validators: []validator.String{stringvalidator.OneOf(
			"soak_time", "branch_restriction", "external_approval", "supersede_pending")},
	}
	attrs["config"] = schema.StringAttribute{
		Required: true,
		Description: "JSON config for the policy type, usually written with jsonencode. soak_time: " +
			"{source_environment, target_environment, duration_seconds}; branch_restriction: {target_environment, branch_pattern}; " +
			"external_approval: {target_environment, required_approvals, approvers}, where approvers (optional) lists organisation members' usernames or `admins` to tell when a release waits; supersede_pending: {target_environment, same_branch_only, cancel_in_progress}.",
	}
	resp.Schema = schema.Schema{
		Description: "A project release policy (guardrail). Import with `<organisation>/<project>/<name>`.",
		Attributes:  attrs,
	}
}

func setCreatePolicyConfig(req *forestv1.CreatePolicyRequest, m proto.Message) {
	switch c := m.(type) {
	case *forestv1.SoakTimeConfig:
		req.Config = &forestv1.CreatePolicyRequest_SoakTime{SoakTime: c}
	case *forestv1.BranchRestrictionConfig:
		req.Config = &forestv1.CreatePolicyRequest_BranchRestriction{BranchRestriction: c}
	case *forestv1.ExternalApprovalConfig:
		req.Config = &forestv1.CreatePolicyRequest_ExternalApproval{ExternalApproval: c}
	case *forestv1.SupersedePendingConfig:
		req.Config = &forestv1.CreatePolicyRequest_SupersedePending{SupersedePending: c}
	}
}

func setUpdatePolicyConfig(req *forestv1.UpdatePolicyRequest, m proto.Message) {
	switch c := m.(type) {
	case *forestv1.SoakTimeConfig:
		req.Config = &forestv1.UpdatePolicyRequest_SoakTime{SoakTime: c}
	case *forestv1.BranchRestrictionConfig:
		req.Config = &forestv1.UpdatePolicyRequest_BranchRestriction{BranchRestriction: c}
	case *forestv1.ExternalApprovalConfig:
		req.Config = &forestv1.UpdatePolicyRequest_ExternalApproval{ExternalApproval: c}
	case *forestv1.SupersedePendingConfig:
		req.Config = &forestv1.UpdatePolicyRequest_SupersedePending{SupersedePending: c}
	}
}

func (r *policyResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan policyModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}
	org, err := r.client.org(plan.Organisation.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Organisation", err.Error())
		return
	}
	plan.Organisation = types.StringValue(org)
	cfg, err := policyConfig(plan.Type.ValueString(), plan.Config.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Policy config", err.Error())
		return
	}
	create := &forestv1.CreatePolicyRequest{
		Project:    projectRef(plan.Organisation, plan.Project),
		Name:       plan.Name.ValueString(),
		PolicyType: policyTypes[plan.Type.ValueString()],
	}
	setCreatePolicyConfig(create, cfg)
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Policies.CreatePolicy(cctx, create)
	if err != nil {
		resp.Diagnostics.AddError("Create policy", err.Error())
		return
	}
	p := out.GetPolicy()
	if !plan.Enabled.ValueBool() {
		if p, err = r.update(ctx, plan, cfg); err != nil {
			resp.Diagnostics.AddError("Disable policy", err.Error())
			return
		}
	}
	r.toModel(p, &plan, &resp.Diagnostics)
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *policyResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state policyModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Policies.ListPolicies(cctx, &forestv1.ListPoliciesRequest{Project: projectRef(state.Organisation, state.Project)})
	if isNotFound(err) {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Read policy", err.Error())
		return
	}
	for _, p := range out.GetPolicies() {
		if p.GetName() == state.Name.ValueString() {
			r.toModel(p, &state, &resp.Diagnostics)
			resp.Diagnostics.Append(resp.State.Set(ctx, state)...)
			return
		}
	}
	resp.State.RemoveResource(ctx)
}

func (r *policyResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan policyModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cfg, err := policyConfig(plan.Type.ValueString(), plan.Config.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Policy config", err.Error())
		return
	}
	p, err := r.update(ctx, plan, cfg)
	if err != nil {
		resp.Diagnostics.AddError("Update policy", err.Error())
		return
	}
	r.toModel(p, &plan, &resp.Diagnostics)
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *policyResource) update(ctx context.Context, plan policyModel, cfg proto.Message) (*forestv1.Policy, error) {
	enabled := plan.Enabled.ValueBool()
	update := &forestv1.UpdatePolicyRequest{
		Project: projectRef(plan.Organisation, plan.Project),
		Name:    plan.Name.ValueString(),
		Enabled: &enabled,
	}
	setUpdatePolicyConfig(update, cfg)
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Policies.UpdatePolicy(cctx, update)
	if err != nil {
		return nil, err
	}
	return out.GetPolicy(), nil
}

func (r *policyResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state policyModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	_, err := r.client.Policies.DeletePolicy(cctx, &forestv1.DeletePolicyRequest{
		Project: projectRef(state.Organisation, state.Project),
		Name:    state.Name.ValueString(),
	})
	if err != nil && !isNotFound(err) && r.exists(ctx, state) {
		resp.Diagnostics.AddError("Delete policy", err.Error())
	}
}

func (r *policyResource) exists(ctx context.Context, state policyModel) bool {
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Policies.ListPolicies(cctx, &forestv1.ListPoliciesRequest{Project: projectRef(state.Organisation, state.Project)})
	if err != nil {
		return true
	}
	for _, p := range out.GetPolicies() {
		if p.GetName() == state.Name.ValueString() {
			return true
		}
	}
	return false
}

func (r *policyResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	importProjectScoped(ctx, req, resp)
}

func (r *policyResource) toModel(p *forestv1.Policy, m *policyModel, diags interface{ AddError(string, string) }) {
	m.ID = types.StringValue(p.GetId())
	m.Enabled = types.BoolValue(p.GetEnabled())
	m.Type = types.StringValue(policyTypeName(p.GetPolicyType()))
	server, err := canonicalJSON(policyConfigOf(p))
	if err != nil {
		diags.AddError("Policy config", fmt.Sprint(err))
		return
	}
	m.Config = keepEquivalent(m.Config, server, canonicalPolicyConfig(m.Type.ValueString()))
}
