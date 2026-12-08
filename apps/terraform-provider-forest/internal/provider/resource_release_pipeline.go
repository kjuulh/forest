package provider

import (
	"context"

	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/types"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

type releasePipelineResource struct{ base }

type releasePipelineModel struct {
	ID           types.String `tfsdk:"id"`
	Organisation types.String `tfsdk:"organisation"`
	Project      types.String `tfsdk:"project"`
	Name         types.String `tfsdk:"name"`
	Enabled      types.Bool   `tfsdk:"enabled"`
	Stages       types.String `tfsdk:"stages"`
}

func newReleasePipelineResource() resource.Resource { return &releasePipelineResource{} }

func (r *releasePipelineResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_release_pipeline"
}

func (r *releasePipelineResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	attrs := projectAttributes()
	attrs["stages"] = schema.StringAttribute{
		Required: true,
		Description: "JSON array of stages in forest.v1.PipelineStage form, usually written with jsonencode: " +
			"`[{ id = \"dev\", deploy = { environment = \"dev\" } }, { id = \"prod\", depends_on = [\"dev\"], deploy = { environment = \"prod\" } }]`. " +
			"Stage kinds: deploy, wait, plan, gate, policy. A plan stage's `approvers` lists who is told when it waits for approval: " +
			"organisation members' usernames or `admins`; it does not limit who may approve.",
	}
	resp.Schema = schema.Schema{
		Description: "A project's release pipeline (a DAG of stages). Import with `<organisation>/<project>/<name>`.",
		Attributes:  attrs,
	}
}

func (r *releasePipelineResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan releasePipelineModel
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
	stages, err := parseStages(plan.Stages.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Release pipeline", err.Error())
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Pipelines.CreateReleasePipeline(cctx, &forestv1.CreateReleasePipelineRequest{
		Project: projectRef(plan.Organisation, plan.Project),
		Name:    plan.Name.ValueString(),
		Stages:  stages,
	})
	if err != nil {
		resp.Diagnostics.AddError("Create release pipeline", err.Error())
		return
	}
	p := out.GetPipeline()
	if !plan.Enabled.ValueBool() {
		if p, err = r.update(ctx, plan, stages); err != nil {
			resp.Diagnostics.AddError("Disable release pipeline", err.Error())
			return
		}
	}
	r.toModel(p, &plan, &resp.Diagnostics)
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *releasePipelineResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state releasePipelineModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Pipelines.ListReleasePipelines(cctx, &forestv1.ListReleasePipelinesRequest{Project: projectRef(state.Organisation, state.Project)})
	if isNotFound(err) {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Read release pipeline", err.Error())
		return
	}
	for _, p := range out.GetPipelines() {
		if p.GetName() == state.Name.ValueString() {
			r.toModel(p, &state, &resp.Diagnostics)
			resp.Diagnostics.Append(resp.State.Set(ctx, state)...)
			return
		}
	}
	resp.State.RemoveResource(ctx)
}

func (r *releasePipelineResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan releasePipelineModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}
	stages, err := parseStages(plan.Stages.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Release pipeline", err.Error())
		return
	}
	p, err := r.update(ctx, plan, stages)
	if err != nil {
		resp.Diagnostics.AddError("Update release pipeline", err.Error())
		return
	}
	r.toModel(p, &plan, &resp.Diagnostics)
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *releasePipelineResource) update(ctx context.Context, plan releasePipelineModel, stages []*forestv1.PipelineStage) (*forestv1.ReleasePipeline, error) {
	enabled := plan.Enabled.ValueBool()
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Pipelines.UpdateReleasePipeline(cctx, &forestv1.UpdateReleasePipelineRequest{
		Project:      projectRef(plan.Organisation, plan.Project),
		Name:         plan.Name.ValueString(),
		Enabled:      &enabled,
		Stages:       stages,
		UpdateStages: true,
	})
	if err != nil {
		return nil, err
	}
	return out.GetPipeline(), nil
}

func (r *releasePipelineResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state releasePipelineModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	_, err := r.client.Pipelines.DeleteReleasePipeline(cctx, &forestv1.DeleteReleasePipelineRequest{
		Project: projectRef(state.Organisation, state.Project),
		Name:    state.Name.ValueString(),
	})
	if err != nil && !isNotFound(err) && r.exists(ctx, state) {
		resp.Diagnostics.AddError("Delete release pipeline", err.Error())
	}
}

func (r *releasePipelineResource) exists(ctx context.Context, state releasePipelineModel) bool {
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Pipelines.ListReleasePipelines(cctx, &forestv1.ListReleasePipelinesRequest{Project: projectRef(state.Organisation, state.Project)})
	if err != nil {
		return true
	}
	for _, p := range out.GetPipelines() {
		if p.GetName() == state.Name.ValueString() {
			return true
		}
	}
	return false
}

func (r *releasePipelineResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	importProjectScoped(ctx, req, resp)
}

func (r *releasePipelineResource) toModel(p *forestv1.ReleasePipeline, m *releasePipelineModel, diags interface{ AddError(string, string) }) {
	m.ID = types.StringValue(p.GetId())
	m.Enabled = types.BoolValue(p.GetEnabled())
	server, err := stagesJSON(p.GetStages())
	if err != nil {
		diags.AddError("Release pipeline stages", err.Error())
		return
	}
	m.Stages = keepEquivalent(m.Stages, server, canonicalStages)
}
