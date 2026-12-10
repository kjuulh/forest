package provider

import (
	"context"
	"fmt"
	"regexp"
	"sort"
	"strconv"

	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/types"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

type destinationResource struct{ base }

type destinationModel struct {
	Organisation             types.String `tfsdk:"organisation"`
	Name                     types.String `tfsdk:"name"`
	Environment              types.String `tfsdk:"environment"`
	Type                     types.String `tfsdk:"type"`
	Metadata                 types.Map    `tfsdk:"metadata"`
	SensitiveMetadata        types.Map    `tfsdk:"sensitive_metadata"`
	SensitiveMetadataVersion types.String `tfsdk:"sensitive_metadata_version"`
	SensitiveKeys            types.List   `tfsdk:"sensitive_keys"`
}

func newDestinationResource() resource.Resource { return &destinationResource{} }

func (r *destinationResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_destination"
}

func (r *destinationResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	replace := []planmodifier.String{stringplanmodifier.RequiresReplace()}
	resp.Schema = schema.Schema{
		Description: "A deployment destination. Sensitive metadata is write-only: it is sent to Forest but never read back into state. " +
			"Prefer a reference to an organisation secret: a `metadata` value `secret://<organisation>/<name>` is resolved by Forest for each release " +
			"(a Terraform destination gets it as `TF_VAR_<key>`), so no value is in this configuration, its state or the destination. " +
			"Import with `<organisation>/<name>`.",
		Attributes: map[string]schema.Attribute{
			"organisation": orgAttribute(),
			"name":         schema.StringAttribute{Required: true, PlanModifiers: replace},
			"environment":  schema.StringAttribute{Required: true, PlanModifiers: replace},
			"type": schema.StringAttribute{
				Required:      true,
				PlanModifiers: replace,
				Description:   "Destination type as `<organisation>/<name>@<version>`, e.g. `forest/terraform@1`.",
			},
			"metadata": schema.MapAttribute{
				ElementType: types.StringType,
				Optional:    true,
				Description: "Non-sensitive metadata, stored in state and compared for drift. A value `secret://<organisation>/<name>` refers to one of the " +
					"destination's own organisation's secrets (`forest_organisation_secret`); it is only a name, so it belongs here rather than in `sensitive_metadata`.",
			},
			"sensitive_metadata": schema.MapAttribute{
				ElementType: types.StringType,
				Optional:    true,
				Sensitive:   true,
				WriteOnly:   true,
				Description: "Sensitive metadata (keys, tokens). Write-only: never stored in state. Requires Terraform 1.11+. " +
					"Change `sensitive_metadata_version` to send new values.",
			},
			"sensitive_metadata_version": schema.StringAttribute{
				Optional:    true,
				Description: "Any value; changing it re-sends `sensitive_metadata`.",
			},
			"sensitive_keys": schema.ListAttribute{
				ElementType: types.StringType,
				Computed:    true,
				Description: "Keys Forest treats as sensitive.",
			},
		},
	}
}

var destinationTypePattern = regexp.MustCompile(`^([^/@]+)/([^/@]+)@(\d+)$`)

func parseDestinationType(s string) (*forestv1.DestinationType, error) {
	m := destinationTypePattern.FindStringSubmatch(s)
	if m == nil {
		return nil, fmt.Errorf("type %q must look like <organisation>/<name>@<version>", s)
	}
	v, err := strconv.ParseUint(m[3], 10, 64)
	if err != nil {
		return nil, err
	}
	return &forestv1.DestinationType{Organisation: m[1], Name: m[2], Version: v}, nil
}

func formatDestinationType(t *forestv1.DestinationType) string {
	return fmt.Sprintf("%s/%s@%d", t.GetOrganisation(), t.GetName(), t.GetVersion())
}

// mergedMetadata combines plain and sensitive metadata for the API, and
// returns the sensitive keys, sorted.
func mergedMetadata(plain, sensitive map[string]string) (map[string]string, []string, error) {
	out := make(map[string]string, len(plain)+len(sensitive))
	for k, v := range plain {
		out[k] = v
	}
	keys := make([]string, 0, len(sensitive))
	for k, v := range sensitive {
		if _, dup := plain[k]; dup {
			return nil, nil, fmt.Errorf("metadata key %q is in both metadata and sensitive_metadata", k)
		}
		out[k] = v
		keys = append(keys, k)
	}
	sort.Strings(keys)
	return out, keys, nil
}

func (r *destinationResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan, config destinationModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.Config.Get(ctx, &config)...)
	if resp.Diagnostics.HasError() {
		return
	}
	org, err := r.client.org(plan.Organisation.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Organisation", err.Error())
		return
	}
	dtype, err := parseDestinationType(plan.Type.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Destination type", err.Error())
		return
	}
	plain := stringMap(ctx, plan.Metadata, &resp.Diagnostics)
	sensitive := stringMap(ctx, config.SensitiveMetadata, &resp.Diagnostics)
	all, keys, err := mergedMetadata(plain, sensitive)
	if err != nil {
		resp.Diagnostics.AddError("Destination metadata", err.Error())
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	created, err := r.client.Destinations.CreateDestination(cctx, &forestv1.CreateDestinationRequest{
		Organisation:  org,
		Name:          plan.Name.ValueString(),
		Environment:   plan.Environment.ValueString(),
		Type:          dtype,
		Metadata:      all,
		SensitiveKeys: keys,
	})
	if err != nil {
		resp.Diagnostics.AddError("Create destination", err.Error())
		return
	}
	for _, w := range created.GetWarnings() {
		resp.Diagnostics.AddWarning("Raw credential in destination metadata", w)
	}
	plan.Organisation = types.StringValue(org)
	r.refresh(ctx, &plan, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *destinationResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state destinationModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	found := r.refresh(ctx, &state, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	if !found {
		resp.State.RemoveResource(ctx)
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, state)...)
}

func (r *destinationResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state, config destinationModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	resp.Diagnostics.Append(req.Config.Get(ctx, &config)...)
	if resp.Diagnostics.HasError() {
		return
	}
	plain := stringMap(ctx, plan.Metadata, &resp.Diagnostics)
	sensitiveDeclared := !config.SensitiveMetadata.IsNull()
	sensitive := stringMap(ctx, config.SensitiveMetadata, &resp.Diagnostics)
	serverSensitive := stringList(ctx, state.SensitiveKeys, &resp.Diagnostics)

	update := &forestv1.UpdateDestinationRequest{
		Organisation: state.Organisation.ValueString(),
		Name:         state.Name.ValueString(),
	}
	switch {
	case sensitiveDeclared || len(serverSensitive) == 0:
		all, keys, err := mergedMetadata(plain, sensitive)
		if err != nil {
			resp.Diagnostics.AddError("Destination metadata", err.Error())
			return
		}
		update.Metadata = all
		update.SensitiveKeys = keys
		update.SetSensitiveKeys = true
		update.MergeMetadata = false
	default:
		removed := removedKeys(stringMap(ctx, state.Metadata, &resp.Diagnostics), plain)
		if len(removed) > 0 {
			resp.Diagnostics.AddError("Cannot remove destination metadata",
				fmt.Sprintf("removing %v would also drop the destination's sensitive values, which Terraform cannot read back. "+
					"Declare `sensitive_metadata` so the provider can send the full set.", removed))
			return
		}
		update.Metadata = plain
		update.MergeMetadata = true
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	updated, err := r.client.Destinations.UpdateDestination(cctx, update)
	if err != nil {
		resp.Diagnostics.AddError("Update destination", err.Error())
		return
	}
	for _, w := range updated.GetWarnings() {
		resp.Diagnostics.AddWarning("Raw credential in destination metadata", w)
	}
	r.refresh(ctx, &plan, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *destinationResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state destinationModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	_, err := r.client.Destinations.DeleteDestination(cctx, &forestv1.DeleteDestinationRequest{
		Organisation: state.Organisation.ValueString(),
		Name:         state.Name.ValueString(),
	})
	if err != nil && !isNotFound(err) {
		resp.Diagnostics.AddError("Delete destination", err.Error())
	}
}

func (r *destinationResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	parts, err := splitID(req.ID, 2, "<organisation>/<name>")
	if err != nil {
		resp.Diagnostics.AddError("Import destination", err.Error())
		return
	}
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("organisation"), parts[0])...)
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("name"), parts[1])...)
}

// refresh fills m from the server. Returns false when the destination is gone.
func (r *destinationResource) refresh(ctx context.Context, m *destinationModel, diags *diag.Diagnostics) bool {
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.Destinations.GetDestinations(cctx, &forestv1.GetDestinationsRequest{Organisation: m.Organisation.ValueString()})
	if err != nil {
		diags.AddError("Read destination", err.Error())
		return false
	}
	for _, d := range out.GetDestinations() {
		if d.GetName() != m.Name.ValueString() {
			continue
		}
		m.Environment = types.StringValue(d.GetEnvironment())
		m.Type = types.StringValue(formatDestinationType(d.GetType()))
		plain := plainMetadata(d.GetMetadata(), d.GetSensitiveKeys())
		if len(plain) == 0 && m.Metadata.IsNull() {
			m.Metadata = types.MapNull(types.StringType)
		} else {
			mv, dd := types.MapValueFrom(ctx, types.StringType, plain)
			diags.Append(dd...)
			m.Metadata = mv
		}
		keys := append([]string{}, d.GetSensitiveKeys()...)
		sort.Strings(keys)
		m.SensitiveKeys = listValue(ctx, keys, diags)
		return true
	}
	return false
}

func plainMetadata(all map[string]string, sensitive []string) map[string]string {
	skip := map[string]bool{}
	for _, k := range sensitive {
		skip[k] = true
	}
	out := map[string]string{}
	for k, v := range all {
		if !skip[k] {
			out[k] = v
		}
	}
	return out
}

func removedKeys(before, after map[string]string) []string {
	var out []string
	for k := range before {
		if _, ok := after[k]; !ok {
			out = append(out, k)
		}
	}
	sort.Strings(out)
	return out
}
