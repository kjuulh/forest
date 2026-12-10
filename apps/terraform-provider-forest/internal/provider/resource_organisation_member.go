package provider

import (
	"context"
	"fmt"

	"github.com/hashicorp/terraform-plugin-framework-validators/stringvalidator"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

type organisationMemberResource struct{ base }

type organisationMemberModel struct {
	Organisation types.String `tfsdk:"organisation"`
	Username     types.String `tfsdk:"username"`
	UserID       types.String `tfsdk:"user_id"`
	Role         types.String `tfsdk:"role"`
}

func newOrganisationMemberResource() resource.Resource { return &organisationMemberResource{} }

func (r *organisationMemberResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_organisation_member"
}

func (r *organisationMemberResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "A user's membership of an organisation. Import with `<organisation>/<username>`.",
		Attributes: map[string]schema.Attribute{
			"organisation": orgAttribute(),
			"username": schema.StringAttribute{
				Required:      true,
				PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()},
			},
			"user_id": schema.StringAttribute{
				Computed:      true,
				PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()},
			},
			"role": schema.StringAttribute{
				Required:   true,
				Validators: []validator.String{stringvalidator.OneOf("admin", "member")},
			},
		},
	}
}

func (r *organisationMemberResource) userID(ctx context.Context, username string) (string, error) {
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Users.GetUser(cctx, &forestv1.GetUserRequest{Identifier: &forestv1.GetUserRequest_Username{Username: username}})
	if err != nil {
		return "", fmt.Errorf("look up user %q: %w", username, err)
	}
	return out.GetUser().GetUserId(), nil
}

func (r *organisationMemberResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan organisationMemberModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}
	org, err := r.client.org(plan.Organisation.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Organisation", err.Error())
		return
	}
	orgID, err := r.client.organisationID(ctx, org)
	if err != nil {
		resp.Diagnostics.AddError("Organisation", err.Error())
		return
	}
	userID, err := r.userID(ctx, plan.Username.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("User", err.Error())
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	_, err = r.client.Organisations.AddMember(cctx, &forestv1.AddMemberRequest{
		OrganisationId: orgID, UserId: userID, Role: plan.Role.ValueString(),
	})
	if err != nil {
		resp.Diagnostics.AddError("Add member", err.Error())
		return
	}
	plan.Organisation = types.StringValue(org)
	plan.UserID = types.StringValue(userID)
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *organisationMemberResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state organisationMemberModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	orgID, err := r.client.organisationID(ctx, state.Organisation.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Organisation", err.Error())
		return
	}
	member, err := r.find(ctx, orgID, state.Username.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Read member", err.Error())
		return
	}
	if member == nil {
		resp.State.RemoveResource(ctx)
		return
	}
	state.UserID = types.StringValue(member.GetUserId())
	state.Role = types.StringValue(member.GetRole())
	resp.Diagnostics.Append(resp.State.Set(ctx, state)...)
}

func (r *organisationMemberResource) find(ctx context.Context, orgID, username string) (*forestv1.OrganisationMember, error) {
	token := ""
	for {
		cctx, cancel := r.client.call(ctx)
		out, err := r.client.Organisations.ListMembers(cctx, &forestv1.ListMembersRequest{
			OrganisationId: orgID, PageSize: 200, PageToken: token,
		})
		cancel()
		if err != nil {
			return nil, err
		}
		for _, m := range out.GetMembers() {
			if m.GetUsername() == username {
				return m, nil
			}
		}
		token = out.GetNextPageToken()
		if token == "" {
			return nil, nil
		}
	}
}

func (r *organisationMemberResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state organisationMemberModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	orgID, err := r.client.organisationID(ctx, state.Organisation.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Organisation", err.Error())
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	_, err = r.client.Organisations.UpdateMemberRole(cctx, &forestv1.UpdateMemberRoleRequest{
		OrganisationId: orgID, UserId: state.UserID.ValueString(), Role: plan.Role.ValueString(),
	})
	if err != nil {
		resp.Diagnostics.AddError("Update member role", err.Error())
		return
	}
	plan.UserID = state.UserID
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *organisationMemberResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state organisationMemberModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	orgID, err := r.client.organisationID(ctx, state.Organisation.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Organisation", err.Error())
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	_, err = r.client.Organisations.RemoveMember(cctx, &forestv1.RemoveMemberRequest{
		OrganisationId: orgID, UserId: state.UserID.ValueString(),
	})
	if err != nil && !isNotFound(err) {
		resp.Diagnostics.AddError("Remove member", err.Error())
	}
}

func (r *organisationMemberResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	parts, err := splitID(req.ID, 2, "<organisation>/<username>")
	if err != nil {
		resp.Diagnostics.AddError("Import member", err.Error())
		return
	}
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("organisation"), parts[0])...)
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("username"), parts[1])...)
}
