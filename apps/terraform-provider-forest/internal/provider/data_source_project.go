package provider

import (
	"context"
	"fmt"

	"github.com/hashicorp/terraform-plugin-framework/datasource"
	"github.com/hashicorp/terraform-plugin-framework/datasource/schema"
	"github.com/hashicorp/terraform-plugin-framework/types"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

type projectDataSource struct{ dataSourceBase }

type projectDataModel struct {
	Organisation types.String `tfsdk:"organisation"`
	Name         types.String `tfsdk:"name"`
	ID           types.String `tfsdk:"id"`
}

func newProjectDataSource() datasource.DataSource { return &projectDataSource{} }

func (d *projectDataSource) Metadata(_ context.Context, req datasource.MetadataRequest, resp *datasource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_project"
}

func (d *projectDataSource) Schema(_ context.Context, _ datasource.SchemaRequest, resp *datasource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "Looks up a project by name within a Forest organisation. The caller needs access to the organisation; scoped OAuth app tokens need `releases:read`. The lookup fails if the server does not return a project UUID.",
		Attributes: map[string]schema.Attribute{
			"organisation": schema.StringAttribute{Optional: true, Computed: true, Description: "Forest organisation name. Defaults to the provider's organisation."},
			"name":         schema.StringAttribute{Required: true},
			"id":           schema.StringAttribute{Computed: true, Description: "The project's immutable Forest UUID."},
		},
	}
}

func (d *projectDataSource) Read(ctx context.Context, req datasource.ReadRequest, resp *datasource.ReadResponse) {
	var m projectDataModel
	resp.Diagnostics.Append(req.Config.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	org, err := d.client.org(m.Organisation.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Read project", err.Error())
		return
	}
	name := m.Name.ValueString()
	cctx, cancel := d.client.call(ctx)
	defer cancel()
	project, err := d.client.releases.GetProject(cctx, &forestv1.GetProjectRequest{Organisation: org, Project: name})
	if err != nil {
		resp.Diagnostics.AddError("Read project", fmt.Sprintf("Look up %q: %v", org+"/"+name, err))
		return
	}
	id := project.GetProjectId()
	if id == "" {
		resp.Diagnostics.AddError("Read project", fmt.Sprintf("Forest returned no project UUID for %q.", org+"/"+name))
		return
	}
	m.Organisation = types.StringValue(org)
	m.ID = types.StringValue(id)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}
