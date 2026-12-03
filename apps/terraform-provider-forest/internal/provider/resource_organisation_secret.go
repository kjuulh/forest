package provider

import (
	"context"
	"fmt"

	"github.com/hashicorp/terraform-plugin-framework/attr"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/int64default"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/setplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/types"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

type organisationSecretResource struct{ base }

type organisationSecretModel struct {
	Organisation          types.String `tfsdk:"organisation"`
	Name                  types.String `tfsdk:"name"`
	ValueWO               types.String `tfsdk:"value_wo"`
	ValueWOVersion        types.String `tfsdk:"value_wo_version"`
	Description           types.String `tfsdk:"description"`
	RotateAfterDays       types.Int64  `tfsdk:"rotate_after_days"`
	UsePolicy             types.Set    `tfsdk:"use_policy"`
	Version               types.Int64  `tfsdk:"version"`
	UpdatedAt             types.String `tfsdk:"updated_at"`
	UpdatedBy             types.String `tfsdk:"updated_by"`
	RotationDue           types.Bool   `tfsdk:"rotation_due"`
	LatestVersionDisabled types.Bool   `tfsdk:"latest_version_disabled"`
	UsedBy                types.List   `tfsdk:"used_by"`
}

var secretUsageType = types.ObjectType{AttrTypes: map[string]attr.Type{
	"kind": types.StringType,
	"name": types.StringType,
	"key":  types.StringType,
}}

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
			"description": schema.StringAttribute{
				Optional:    true,
				Computed:    true,
				Default:     stringdefault.StaticString(""),
				Description: "What the secret is for, shown to organisation members.",
			},
			"rotate_after_days": schema.Int64Attribute{
				Optional:    true,
				Computed:    true,
				Default:     int64default.StaticInt64(0),
				Description: "Flag the secret as due for rotation this many days after its value was last set; 0 for none.",
			},
			"use_policy": schema.SetAttribute{
				ElementType:   types.StringType,
				Optional:      true,
				Computed:      true,
				PlanModifiers: []planmodifier.Set{setplanmodifier.UseStateForUnknown()},
				Description: "Who may use the secret: `destination:<name>`, `environment:<name>`, `project:<name>` or `integration:<id>`, " +
					"with `*` matching any characters but `/` and `**` matching any characters. A use matching any selector is allowed " +
					"and every other use fails closed; only an organisation admin may then point a destination at the secret. " +
					"`[]` allows any destination or integration in the organisation. Leaving the attribute out does not manage the " +
					"policy: Terraform keeps whatever Forest has (any use, for a new secret) and never resets it.",
			},
			"version":    schema.Int64Attribute{Computed: true, Description: "Forest's version of the value; increments on every change."},
			"updated_at": schema.StringAttribute{Computed: true, Description: "When the value was last set."},
			"updated_by": schema.StringAttribute{Computed: true},
			"rotation_due": schema.BoolAttribute{
				Computed:    true,
				Description: "`rotate_after_days` is set and the value is older than that.",
			},
			"latest_version_disabled": schema.BoolAttribute{
				Computed:    true,
				Description: "The latest version was disabled, so every use fails until a new value is set.",
			},
			"used_by": schema.ListAttribute{
				ElementType: secretUsageType,
				Computed:    true,
				Description: "What refers to the secret: destinations by metadata key (`kind = \"destination\"`, `name`, `key`) and event sinks that send it as their credential (`kind = \"event_sink\"`, `key = \"credential\"`).",
			},
		},
	}
}

// settingsOf sends use_policy only when the configuration sets it, so leaving
// it out never widens a policy someone set outside Terraform.
func settingsOf(ctx context.Context, m organisationSecretModel) (*string, *uint32, *forestv1.SecretUsePolicy, error) {
	description := m.Description.ValueString()
	days := m.RotateAfterDays.ValueInt64()
	if days < 0 || days > 3650 {
		return nil, nil, nil, fmt.Errorf("rotate_after_days is 0 to 3650")
	}
	rotate := uint32(days)
	if m.UsePolicy.IsNull() || m.UsePolicy.IsUnknown() {
		return &description, &rotate, nil, nil
	}
	selectors := []string{}
	if diags := m.UsePolicy.ElementsAs(ctx, &selectors, false); diags.HasError() {
		return nil, nil, nil, fmt.Errorf("use_policy: %v", diags)
	}
	return &description, &rotate, &forestv1.SecretUsePolicy{Selectors: selectors}, nil
}

func (r *organisationSecretResource) set(ctx context.Context, org, name, value string, m organisationSecretModel) (*forestv1.OrgSecret, error) {
	description, rotate, policy, err := settingsOf(ctx, m)
	if err != nil {
		return nil, err
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Secrets.SetSecret(cctx, &forestv1.SetSecretRequest{
		Organisation: org, Name: name, Value: value,
		Description: description, RotateAfterDays: rotate, UsePolicy: policy,
	})
	if err != nil {
		return nil, err
	}
	return out.GetSecret(), nil
}

func (r *organisationSecretResource) configure(ctx context.Context, org, name string, m organisationSecretModel) (*forestv1.OrgSecret, error) {
	description, rotate, policy, err := settingsOf(ctx, m)
	if err != nil {
		return nil, err
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Secrets.UpdateSecret(cctx, &forestv1.UpdateSecretRequest{
		Organisation: org, Name: name,
		Description: description, RotateAfterDays: rotate, UsePolicy: policy,
	})
	if err != nil {
		return nil, err
	}
	return out.GetSecret(), nil
}

func withConfigPolicy(plan, config organisationSecretModel) organisationSecretModel {
	plan.UsePolicy = config.UsePolicy
	return plan
}

func secretToModel(s *forestv1.OrgSecret, m *organisationSecretModel) {
	m.Version = types.Int64Value(s.GetVersion())
	m.UpdatedAt = types.StringValue(s.GetUpdatedAt())
	m.UpdatedBy = types.StringValue(s.GetUpdatedBy())
	m.Description = types.StringValue(s.GetDescription())
	m.RotateAfterDays = types.Int64Value(int64(s.GetRotateAfterDays()))
	policy := make([]attr.Value, 0, len(s.GetUsePolicy()))
	for _, p := range s.GetUsePolicy() {
		policy = append(policy, types.StringValue(p))
	}
	m.UsePolicy = types.SetValueMust(types.StringType, policy)
	m.RotationDue = types.BoolValue(s.GetRotationDue())
	m.LatestVersionDisabled = types.BoolValue(s.GetLatestVersionDisabled())
	uses := make([]attr.Value, 0, len(s.GetUsedBy()))
	for _, u := range s.GetUsedBy() {
		uses = append(uses, types.ObjectValueMust(secretUsageType.AttrTypes, map[string]attr.Value{
			"kind": types.StringValue(u.GetKind()),
			"name": types.StringValue(u.GetName()),
			"key":  types.StringValue(u.GetKey()),
		}))
	}
	m.UsedBy = types.ListValueMust(secretUsageType, uses)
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
	s, err := r.set(ctx, org, plan.Name.ValueString(), config.ValueWO.ValueString(), withConfigPolicy(plan, config))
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
	out, err := r.client.Secrets.GetSecret(cctx, &forestv1.GetSecretRequest{
		Organisation: state.Organisation.ValueString(), Name: state.Name.ValueString(),
	})
	if isNotFound(err) {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Read secret", err.Error())
		return
	}
	secretToModel(out.GetSecret(), &state)
	resp.Diagnostics.Append(resp.State.Set(ctx, state)...)
}

func (r *organisationSecretResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state, config organisationSecretModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	resp.Diagnostics.Append(req.Config.Get(ctx, &config)...)
	if resp.Diagnostics.HasError() {
		return
	}
	org, name := state.Organisation.ValueString(), state.Name.ValueString()
	var s *forestv1.OrgSecret
	var err error
	if !plan.ValueWOVersion.Equal(state.ValueWOVersion) {
		if config.ValueWO.IsNull() || config.ValueWO.ValueString() == "" {
			resp.Diagnostics.AddAttributeError(path.Root("value_wo"), "Missing value",
				"value_wo_version changed, so value_wo must hold the new value.")
			return
		}
		s, err = r.set(ctx, org, name, config.ValueWO.ValueString(), withConfigPolicy(plan, config))
	} else {
		s, err = r.configure(ctx, org, name, withConfigPolicy(plan, config))
	}
	if err != nil {
		resp.Diagnostics.AddError("Update secret", err.Error())
		return
	}
	secretToModel(s, &plan)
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
