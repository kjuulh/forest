package provider

import (
	"context"

	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/booldefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/types"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

type orgRuleSetResource struct{ base }

type orgRuleSetModel struct {
	Organisation types.String `tfsdk:"organisation"`
	Name         types.String `tfsdk:"name"`
	Enabled      types.Bool   `tfsdk:"enabled"`
	Spec         types.String `tfsdk:"spec"`
}

func newOrgRuleSetResource() resource.Resource { return &orgRuleSetResource{} }

func (r *orgRuleSetResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_org_rule_set"
}

func (r *orgRuleSetResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "An organisation rule set: policies, triggers and release pipelines applied to every project its selector matches. " +
			"Import with `<organisation>/<name>`.",
		Attributes: map[string]schema.Attribute{
			"organisation": orgAttribute(),
			"name": schema.StringAttribute{
				Required:      true,
				PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()},
			},
			"enabled": schema.BoolAttribute{Optional: true, Computed: true, Default: booldefault.StaticBool(true)},
			"spec": schema.StringAttribute{
				Required: true,
				Description: "JSON of the rule set's selector and rules in forest.v1.OrgRuleSet form, usually written with jsonencode: " +
					"{ selector = { include_projects = [...] }, policies = [...], triggers = [...], release_pipelines = [...] }.",
			},
		},
	}
}

func (r *orgRuleSetResource) message(plan orgRuleSetModel) (*forestv1.OrgRuleSet, error) {
	rs, err := parseRuleSetSpec(plan.Spec.ValueString())
	if err != nil {
		return nil, err
	}
	rs.Organisation = plan.Organisation.ValueString()
	rs.Name = plan.Name.ValueString()
	rs.Enabled = plan.Enabled.ValueBool()
	return rs, nil
}

func (r *orgRuleSetResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan orgRuleSetModel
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
	rs, err := r.message(plan)
	if err != nil {
		resp.Diagnostics.AddError("Rule set", err.Error())
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.OrgRules.CreateOrgRuleSet(cctx, &forestv1.CreateOrgRuleSetRequest{RuleSet: rs})
	if err != nil {
		resp.Diagnostics.AddError("Create rule set", err.Error())
		return
	}
	r.toModel(out.GetRuleSet(), &plan, &resp.Diagnostics)
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *orgRuleSetResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state orgRuleSetModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.OrgRules.ListOrgRuleSets(cctx, &forestv1.ListOrgRuleSetsRequest{Organisation: state.Organisation.ValueString()})
	if err != nil {
		resp.Diagnostics.AddError("Read rule set", err.Error())
		return
	}
	for _, rs := range out.GetRuleSets() {
		if rs.GetName() == state.Name.ValueString() {
			r.toModel(rs, &state, &resp.Diagnostics)
			resp.Diagnostics.Append(resp.State.Set(ctx, state)...)
			return
		}
	}
	resp.State.RemoveResource(ctx)
}

func (r *orgRuleSetResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan orgRuleSetModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}
	rs, err := r.message(plan)
	if err != nil {
		resp.Diagnostics.AddError("Rule set", err.Error())
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.OrgRules.UpdateOrgRuleSet(cctx, &forestv1.UpdateOrgRuleSetRequest{RuleSet: rs})
	if err != nil {
		resp.Diagnostics.AddError("Update rule set", err.Error())
		return
	}
	r.toModel(out.GetRuleSet(), &plan, &resp.Diagnostics)
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *orgRuleSetResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state orgRuleSetModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	_, err := r.client.OrgRules.DeleteOrgRuleSet(cctx, &forestv1.DeleteOrgRuleSetRequest{
		Organisation: state.Organisation.ValueString(),
		Name:         state.Name.ValueString(),
	})
	if err != nil && !isNotFound(err) && r.exists(ctx, state) {
		resp.Diagnostics.AddError("Delete rule set", err.Error())
	}
}

func (r *orgRuleSetResource) exists(ctx context.Context, state orgRuleSetModel) bool {
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.OrgRules.ListOrgRuleSets(cctx, &forestv1.ListOrgRuleSetsRequest{Organisation: state.Organisation.ValueString()})
	if err != nil {
		return true
	}
	for _, rs := range out.GetRuleSets() {
		if rs.GetName() == state.Name.ValueString() {
			return true
		}
	}
	return false
}

func (r *orgRuleSetResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	parts, err := splitID(req.ID, 2, "<organisation>/<name>")
	if err != nil {
		resp.Diagnostics.AddError("Import rule set", err.Error())
		return
	}
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("organisation"), parts[0])...)
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("name"), parts[1])...)
}

func (r *orgRuleSetResource) toModel(rs *forestv1.OrgRuleSet, m *orgRuleSetModel, diags interface{ AddError(string, string) }) {
	m.Enabled = types.BoolValue(rs.GetEnabled())
	server, err := ruleSetSpecJSON(rs)
	if err != nil {
		diags.AddError("Rule set spec", err.Error())
		return
	}
	m.Spec = keepEquivalent(m.Spec, server, canonicalRuleSetSpec)
}
