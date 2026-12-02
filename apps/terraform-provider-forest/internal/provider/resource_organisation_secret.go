package provider

import (
	"context"

	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/types"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

type organisationSecretResource struct{ base }

type organisationSecretModel struct {
	Organisation   types.String `tfsdk:"organisation"`
	Name           types.String `tfsdk:"name"`
	ValueWO        types.String `tfsdk:"value_wo"`
	ValueWOVersion types.String `tfsdk:"value_wo_version"`
	Version        types.Int64  `tfsdk:"version"`
	UpdatedAt      types.String `tfsdk:"updated_at"`
	UpdatedBy      types.String `tfsdk:"updated_by"`
}

func newOrganisationSecretResource() resource.Resource { return &organisationSecretResource{} }

func (r *organisationSecretResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_organisation_secret"
}

func (r *organisationSecretResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "An organisation secret. The value is write-only: Terraform sends it to Forest and never stores or reads it back. " +
			"Import with `<organisation>/<name>`; an imported secret keeps its value until `value_wo_version` changes.",
		Attributes: map[string]schema.Attribute{
			"organisation": orgAttribute(),
			"name": schema.StringAttribute{
				Required:      true,
				PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()},
			},
			"value_wo": schema.StringAttribute{
				Optional:    true,
				Sensitive:   true,
				WriteOnly:   true,
				Description: "The value. Write-only (Terraform 1.11+); required when creating. Change `value_wo_version` to send a new value.",
			},
			"value_wo_version": schema.StringAttribute{
				Optional:    true,
				Description: "Any value; changing it sends `value_wo` again.",
			},
			"version":    schema.Int64Attribute{Computed: true, Description: "Forest's version of the value; increments on every change."},
			"updated_at": schema.StringAttribute{Computed: true},
			"updated_by": schema.StringAttribute{Computed: true},
		},
	}
}

func (r *organisationSecretResource) set(ctx context.Context, org, name, value string) (*forestv1.OrgSecret, error) {
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Secrets.SetSecret(cctx, &forestv1.SetSecretRequest{Organisation: org, Name: name, Value: value})
	if err != nil {
		return nil, err
	}
	return out.GetSecret(), nil
}

func secretToModel(s *forestv1.OrgSecret, m *organisationSecretModel) {
	m.Version = types.Int64Value(s.GetVersion())
	m.UpdatedAt = types.StringValue(s.GetUpdatedAt())
	m.UpdatedBy = types.StringValue(s.GetUpdatedBy())
	m.ValueWO = types.StringNull()
}

func (r *organisationSecretResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan, config organisationSecretModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.Config.Get(ctx, &config)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if config.ValueWO.IsNull() || config.ValueWO.ValueString() == "" {
		resp.Diagnostics.AddAttributeError(path.Root("value_wo"), "Missing value", "value_wo is required when creating a secret.")
		return
	}
	org, err := r.client.org(plan.Organisation.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Organisation", err.Error())
		return
	}
	s, err := r.set(ctx, org, plan.Name.ValueString(), config.ValueWO.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Set secret", err.Error())
		return
	}
	plan.Organisation = types.StringValue(org)
	secretToModel(s, &plan)
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *organisationSecretResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state organisationSecretModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Secrets.ListSecrets(cctx, &forestv1.ListSecretsRequest{Organisation: state.Organisation.ValueString()})
	if err != nil {
		resp.Diagnostics.AddError("Read secret", err.Error())
		return
	}
	for _, s := range out.GetSecrets() {
		if s.GetName() == state.Name.ValueString() {
			secretToModel(s, &state)
			resp.Diagnostics.Append(resp.State.Set(ctx, state)...)
			return
		}
	}
	resp.State.RemoveResource(ctx)
}

func (r *organisationSecretResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state, config organisationSecretModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	resp.Diagnostics.Append(req.Config.Get(ctx, &config)...)
	if resp.Diagnostics.HasError() {
		return
	}
	plan.Version, plan.UpdatedAt, plan.UpdatedBy = state.Version, state.UpdatedAt, state.UpdatedBy
	if !plan.ValueWOVersion.Equal(state.ValueWOVersion) {
		if config.ValueWO.IsNull() || config.ValueWO.ValueString() == "" {
			resp.Diagnostics.AddAttributeError(path.Root("value_wo"), "Missing value",
				"value_wo_version changed, so value_wo must hold the new value.")
			return
		}
		s, err := r.set(ctx, state.Organisation.ValueString(), state.Name.ValueString(), config.ValueWO.ValueString())
		if err != nil {
			resp.Diagnostics.AddError("Set secret", err.Error())
			return
		}
		secretToModel(s, &plan)
	}
	plan.ValueWO = types.StringNull()
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *organisationSecretResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state organisationSecretModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	_, err := r.client.Secrets.DeleteSecret(cctx, &forestv1.DeleteSecretRequest{
		Organisation: state.Organisation.ValueString(), Name: state.Name.ValueString(),
	})
	if err != nil && !isNotFound(err) {
		resp.Diagnostics.AddError("Delete secret", err.Error())
	}
}

func (r *organisationSecretResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	parts, err := splitID(req.ID, 2, "<organisation>/<name>")
	if err != nil {
		resp.Diagnostics.AddError("Import secret", err.Error())
		return
	}
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("organisation"), parts[0])...)
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("name"), parts[1])...)
}
