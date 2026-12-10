package provider

import (
	"context"

	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/booldefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/types"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

type triggerResource struct{ base }

type triggerModel struct {
	ID                   types.String `tfsdk:"id"`
	Organisation         types.String `tfsdk:"organisation"`
	Project              types.String `tfsdk:"project"`
	Name                 types.String `tfsdk:"name"`
	Enabled              types.Bool   `tfsdk:"enabled"`
	BranchPattern        types.String `tfsdk:"branch_pattern"`
	TitlePattern         types.String `tfsdk:"title_pattern"`
	AuthorPattern        types.String `tfsdk:"author_pattern"`
	CommitMessagePattern types.String `tfsdk:"commit_message_pattern"`
	SourceTypePattern    types.String `tfsdk:"source_type_pattern"`
	TargetEnvironments   types.List   `tfsdk:"target_environments"`
	TargetDestinations   types.List   `tfsdk:"target_destinations"`
	ForceRelease         types.Bool   `tfsdk:"force_release"`
	UsePipeline          types.Bool   `tfsdk:"use_pipeline"`
}

func newTriggerResource() resource.Resource { return &triggerResource{} }

func (r *triggerResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_trigger"
}

func projectAttributes() map[string]schema.Attribute {
	replace := []planmodifier.String{stringplanmodifier.RequiresReplace()}
	return map[string]schema.Attribute{
		"id": schema.StringAttribute{
			Computed:      true,
			PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()},
		},
		"organisation": orgAttribute(),
		"project":      schema.StringAttribute{Required: true, PlanModifiers: replace},
		"name":         schema.StringAttribute{Required: true, PlanModifiers: replace},
		"enabled": schema.BoolAttribute{
			Optional: true,
			Computed: true,
			Default:  booldefault.StaticBool(true),
		},
	}
}

func (r *triggerResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	attrs := projectAttributes()
	pattern := func(desc string) schema.Attribute {
		return schema.StringAttribute{Optional: true, Description: desc + " Unanchored regex."}
	}
	attrs["branch_pattern"] = pattern("Release only commits on matching branches.")
	attrs["title_pattern"] = pattern("Release only matching titles.")
	attrs["author_pattern"] = pattern("Release only matching authors.")
	attrs["commit_message_pattern"] = pattern("Release only matching commit messages.")
	attrs["source_type_pattern"] = pattern("Release only matching source types (e.g. ci).")
	attrs["target_environments"] = schema.ListAttribute{ElementType: types.StringType, Optional: true, Computed: true}
	attrs["target_destinations"] = schema.ListAttribute{ElementType: types.StringType, Optional: true, Computed: true}
	attrs["force_release"] = schema.BoolAttribute{Optional: true, Computed: true, Default: booldefault.StaticBool(false)}
	attrs["use_pipeline"] = schema.BoolAttribute{
		Optional: true, Computed: true, Default: booldefault.StaticBool(false),
		Description: "Run the project's whole release pipeline, prod stages included, not just the targets.",
	}
	resp.Schema = schema.Schema{
		Description: "A project release trigger. Import with `<organisation>/<project>/<name>`.",
		Attributes:  attrs,
	}
}

func (r *triggerResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan triggerModel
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
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Triggers.CreateTrigger(cctx, &forestv1.CreateTriggerRequest{
		Project:              projectRef(plan.Organisation, plan.Project),
		Name:                 plan.Name.ValueString(),
		BranchPattern:        optString(plan.BranchPattern),
		TitlePattern:         optString(plan.TitlePattern),
		AuthorPattern:        optString(plan.AuthorPattern),
		CommitMessagePattern: optString(plan.CommitMessagePattern),
		SourceTypePattern:    optString(plan.SourceTypePattern),
		TargetEnvironments:   stringList(ctx, plan.TargetEnvironments, &resp.Diagnostics),
		TargetDestinations:   stringList(ctx, plan.TargetDestinations, &resp.Diagnostics),
		ForceRelease:         plan.ForceRelease.ValueBool(),
		UsePipeline:          plan.UsePipeline.ValueBool(),
	})
	if err != nil {
		resp.Diagnostics.AddError("Create trigger", err.Error())
		return
	}
	t := out.GetTrigger()
	if !plan.Enabled.ValueBool() {
		t, err = r.update(ctx, plan, &resp.Diagnostics)
		if err != nil {
			resp.Diagnostics.AddError("Disable trigger", err.Error())
			return
		}
	}
	triggerToModel(ctx, t, &plan, &resp.Diagnostics)
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *triggerResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state triggerModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Triggers.ListTriggers(cctx, &forestv1.ListTriggersRequest{Project: projectRef(state.Organisation, state.Project)})
	if isNotFound(err) {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Read trigger", err.Error())
		return
	}
	for _, t := range out.GetTriggers() {
		if t.GetName() == state.Name.ValueString() {
			triggerToModel(ctx, t, &state, &resp.Diagnostics)
			resp.Diagnostics.Append(resp.State.Set(ctx, state)...)
			return
		}
	}
	resp.State.RemoveResource(ctx)
}

func (r *triggerResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan triggerModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}
	t, err := r.update(ctx, plan, &resp.Diagnostics)
	if err != nil {
		resp.Diagnostics.AddError("Update trigger", err.Error())
		return
	}
	triggerToModel(ctx, t, &plan, &resp.Diagnostics)
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *triggerResource) update(ctx context.Context, plan triggerModel, diags *diag.Diagnostics) (*forestv1.Trigger, error) {
	enabled, force, pipeline := plan.Enabled.ValueBool(), plan.ForceRelease.ValueBool(), plan.UsePipeline.ValueBool()
	req := &forestv1.UpdateTriggerRequest{
		Project:              projectRef(plan.Organisation, plan.Project),
		Name:                 plan.Name.ValueString(),
		Enabled:              &enabled,
		BranchPattern:        optString(plan.BranchPattern),
		TitlePattern:         optString(plan.TitlePattern),
		AuthorPattern:        optString(plan.AuthorPattern),
		CommitMessagePattern: optString(plan.CommitMessagePattern),
		SourceTypePattern:    optString(plan.SourceTypePattern),
		TargetEnvironments:   stringList(ctx, plan.TargetEnvironments, diags),
		TargetDestinations:   stringList(ctx, plan.TargetDestinations, diags),
		ForceRelease:         &force,
		UsePipeline:          &pipeline,
	}
	if req.BranchPattern == nil && req.TitlePattern == nil && req.AuthorPattern == nil &&
		req.CommitMessagePattern == nil && req.SourceTypePattern == nil {
		empty := ""
		req.BranchPattern = &empty
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Triggers.UpdateTrigger(cctx, req)
	if err != nil {
		return nil, err
	}
	return out.GetTrigger(), nil
}

func (r *triggerResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state triggerModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	_, err := r.client.Triggers.DeleteTrigger(cctx, &forestv1.DeleteTriggerRequest{
		Project: projectRef(state.Organisation, state.Project),
		Name:    state.Name.ValueString(),
	})
	if err != nil && !isNotFound(err) && r.exists(ctx, state) {
		resp.Diagnostics.AddError("Delete trigger", err.Error())
	}
}

// exists reports whether the trigger is still there, so deleting one that
// was already removed outside Terraform succeeds.
func (r *triggerResource) exists(ctx context.Context, state triggerModel) bool {
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Triggers.ListTriggers(cctx, &forestv1.ListTriggersRequest{Project: projectRef(state.Organisation, state.Project)})
	if err != nil {
		return true
	}
	for _, t := range out.GetTriggers() {
		if t.GetName() == state.Name.ValueString() {
			return true
		}
	}
	return false
}

func (r *triggerResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	importProjectScoped(ctx, req, resp)
}

func triggerToModel(ctx context.Context, t *forestv1.Trigger, m *triggerModel, diags *diag.Diagnostics) {
	m.ID = types.StringValue(t.GetId())
	m.Enabled = types.BoolValue(t.GetEnabled())
	m.BranchPattern = patternValue(t.BranchPattern)
	m.TitlePattern = patternValue(t.TitlePattern)
	m.AuthorPattern = patternValue(t.AuthorPattern)
	m.CommitMessagePattern = patternValue(t.CommitMessagePattern)
	m.SourceTypePattern = patternValue(t.SourceTypePattern)
	m.TargetEnvironments = listValue(ctx, t.GetTargetEnvironments(), diags)
	m.TargetDestinations = listValue(ctx, t.GetTargetDestinations(), diags)
	m.ForceRelease = types.BoolValue(t.GetForceRelease())
	m.UsePipeline = types.BoolValue(t.GetUsePipeline())
}
