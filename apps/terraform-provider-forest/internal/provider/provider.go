package provider

import (
	"context"
	"os"

	"github.com/hashicorp/terraform-plugin-framework/datasource"
	"github.com/hashicorp/terraform-plugin-framework/provider"
	"github.com/hashicorp/terraform-plugin-framework/provider/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/types"
)

type forestProvider struct {
	version string
}

type providerModel struct {
	Server       types.String `tfsdk:"server"`
	Token        types.String `tfsdk:"token"`
	Organisation types.String `tfsdk:"organisation"`
}

func New(version string) func() provider.Provider {
	return func() provider.Provider { return &forestProvider{version: version} }
}

func (p *forestProvider) Metadata(_ context.Context, _ provider.MetadataRequest, resp *provider.MetadataResponse) {
	resp.TypeName = "forest"
	resp.Version = p.version
}

func (p *forestProvider) Schema(_ context.Context, _ provider.SchemaRequest, resp *provider.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "Manages a Forest organisation's configuration through forest-server's API.",
		Attributes: map[string]schema.Attribute{
			"server": schema.StringAttribute{
				Optional:    true,
				Description: "forest-server's gRPC URL, e.g. https://api.forest.understory.sh. Defaults to FOREST_SERVER.",
			},
			"token": schema.StringAttribute{
				Optional:    true,
				Sensitive:   true,
				Description: "An organisation app token (or a personal access token). Defaults to FOREST_TOKEN.",
			},
			"organisation": schema.StringAttribute{
				Optional:    true,
				Description: "Organisation resources belong to unless they set their own. Defaults to FOREST_ORGANISATION.",
			},
		},
	}
}

func (p *forestProvider) Configure(ctx context.Context, req provider.ConfigureRequest, resp *provider.ConfigureResponse) {
	var cfg providerModel
	resp.Diagnostics.Append(req.Config.Get(ctx, &cfg)...)
	if resp.Diagnostics.HasError() {
		return
	}

	server := valueOrEnv(cfg.Server, "FOREST_SERVER")
	token := valueOrEnv(cfg.Token, "FOREST_TOKEN")
	organisation := valueOrEnv(cfg.Organisation, "FOREST_ORGANISATION")
	if server == "" || token == "" {
		resp.Diagnostics.AddError(
			"Forest provider is not configured",
			"Set `server` and `token` on the provider, or FOREST_SERVER and FOREST_TOKEN.",
		)
		return
	}

	client, err := NewClient(server, token, organisation)
	if err != nil {
		resp.Diagnostics.AddError("Cannot reach forest-server", err.Error())
		return
	}
	resp.ResourceData = client
	resp.DataSourceData = client
}

func (p *forestProvider) Resources(_ context.Context) []func() resource.Resource {
	return []func() resource.Resource{
		newEnvironmentResource,
		newDestinationResource,
		newTriggerResource,
		newReleasePipelineResource,
		newPolicyResource,
		newOrgRuleSetResource,
		newOrganisationMemberResource,
		newOrganisationSecretResource,
		newEventSinkResource,
	}
}

func (p *forestProvider) DataSources(_ context.Context) []func() datasource.DataSource {
	return []func() datasource.DataSource{newOrganisationDataSource, newProjectDataSource}
}

func valueOrEnv(v types.String, env string) string {
	if !v.IsNull() && !v.IsUnknown() && v.ValueString() != "" {
		return v.ValueString()
	}
	return os.Getenv(env)
}
