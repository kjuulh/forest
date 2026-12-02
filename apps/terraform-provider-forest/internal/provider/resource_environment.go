package provider

import (
	"context"

	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/int64default"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/types"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

type environmentResource struct{ base }

type environmentModel struct {
	ID           types.String `tfsdk:"id"`
	Organisation types.String `tfsdk:"organisation"`
	Name         types.String `tfsdk:"name"`
	Description  types.String `tfsdk:"description"`
	SortOrder    types.Int64  `tfsdk:"sort_order"`
}

func newEnvironmentResource() resource.Resource { return &environmentResource{} }

func (r *environmentResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_environment"
}

func (r *environmentResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "An environment (dev, staging, prod) in an organisation. Import with `<organisation>/<name>`.",
		Attributes: map[string]schema.Attribute{
			"id": schema.StringAttribute{
				Computed:      true,
				Description:   "Forest's id for the environment.",
				PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()},
			},
			"organisation": orgAttribute(),
			"name": schema.StringAttribute{
				Required:      true,
				PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()},
			},
			"description": schema.StringAttribute{Optional: true},
			"sort_order": schema.Int64Attribute{
				Optional:    true,
				Computed:    true,
				Default:     int64default.StaticInt64(0),
				Description: "Order in listings; lower comes first.",
			},
		},
	}
}

func (r *environmentResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan environmentModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}
	org, err := r.client.org(plan.Organisation.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Organisation", err.Error())
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Environments.CreateEnvironment(cctx, &forestv1.CreateEnvironmentRequest{
		Organisation: org,
		Name:         plan.Name.ValueString(),
		Description:  optString(plan.Description),
		SortOrder:    int32(plan.SortOrder.ValueInt64()),
	})
	if err != nil {
		resp.Diagnostics.AddError("Create environment", err.Error())
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, environmentFromProto(out.GetEnvironment()))...)
}

func (r *environmentResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state environmentModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	env, err := r.get(ctx, state.Organisation.ValueString(), state.Name.ValueString())
	if isNotFound(err) {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Read environment", err.Error())
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, environmentFromProto(env))...)
}

func (r *environmentResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state environmentModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	sort := int32(plan.SortOrder.ValueInt64())
	description := plan.Description.ValueString()
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Environments.UpdateEnvironment(cctx, &forestv1.UpdateEnvironmentRequest{
		Id:          state.ID.ValueString(),
		Description: &description,
		SortOrder:   &sort,
	})
	if err != nil {
		resp.Diagnostics.AddError("Update environment", err.Error())
		return
	}
	m := environmentFromProto(out.GetEnvironment())
	if plan.Description.IsNull() && description == "" {
		m.Description = types.StringNull()
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *environmentResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state environmentModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	_, err := r.client.Environments.DeleteEnvironment(cctx, &forestv1.DeleteEnvironmentRequest{Id: state.ID.ValueString()})
	if err != nil && !isNotFound(err) {
		resp.Diagnostics.AddError("Delete environment", err.Error())
	}
}

func (r *environmentResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	parts, err := splitID(req.ID, 2, "<organisation>/<name>")
	if err != nil {
		resp.Diagnostics.AddError("Import environment", err.Error())
		return
	}
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("organisation"), parts[0])...)
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("name"), parts[1])...)
}

func (r *environmentResource) get(ctx context.Context, org, name string) (*forestv1.Environment, error) {
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Environments.GetEnvironment(cctx, &forestv1.GetEnvironmentRequest{
		Identifier: &forestv1.GetEnvironmentRequest_Lookup{Lookup: &forestv1.EnvironmentLookup{Organisation: org, Name: name}},
	})
	if err != nil {
		return nil, err
	}
	return out.GetEnvironment(), nil
}

func environmentFromProto(e *forestv1.Environment) environmentModel {
	return environmentModel{
		ID:           types.StringValue(e.GetId()),
		Organisation: types.StringValue(e.GetOrganisation()),
		Name:         types.StringValue(e.GetName()),
		Description:  stringOrNull(e.Description),
		SortOrder:    types.Int64Value(int64(e.GetSortOrder())),
	}
}
