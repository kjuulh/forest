package provider

import (
	"context"
	"sort"

	"github.com/hashicorp/terraform-plugin-framework/attr"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/booldefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/setdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

type eventSinkResource struct{ base }

type eventSinkModel struct {
	Organisation types.String `tfsdk:"organisation"`
	Name         types.String `tfsdk:"name"`
	Sink         types.String `tfsdk:"sink"`
	Credential   types.String `tfsdk:"credential"`
	Projects     types.Set    `tfsdk:"projects"`
	Environments types.Set    `tfsdk:"environments"`
	EventTypes   types.Set    `tfsdk:"event_types"`
	Mapping      types.String `tfsdk:"mapping"`
	Enabled      types.Bool   `tfsdk:"enabled"`
	ID           types.String `tfsdk:"id"`
	Revision     types.Int64  `tfsdk:"revision"`
}

func newEventSinkResource() resource.Resource { return &eventSinkResource{} }

func (r *eventSinkResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_event_sink"
}

func (r *eventSinkResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	filter := func(description string) schema.SetAttribute {
		return schema.SetAttribute{
			ElementType: types.StringType,
			Optional:    true,
			Computed:    true,
			Default:     setdefault.StaticValue(types.SetValueMust(types.StringType, []attr.Value{})),
			Description: description,
		}
	}
	resp.Schema = schema.Schema{
		Description: "An organisation event sink: which Forest integration events (such as `deployment.succeeded`) are sent to an " +
			"operator-provided sink, and how a Rhai mapping turns each one into the sink's payload. Forest stores the definition; " +
			"Forage delivers it, previews it and shows its deliveries. Import with `<organisation>/<name>`.",
		Attributes: map[string]schema.Attribute{
			"organisation": orgAttribute(),
			"name": schema.StringAttribute{
				Required:      true,
				PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()},
				Description:   "1-64 characters of `A-Z`, `a-z`, `0-9`, `-`, `_` and `.`. Changing it replaces the sink, which starts a new delivery history.",
			},
			"sink": schema.StringAttribute{
				Required: true,
				Description: "A sink kind your Forest operator offers the organisation, such as `dash0` (Forage's Install event sink page lists them). " +
					"Forest checks only its form; a kind the organisation is not offered is shown as unavailable in Forage and its deliveries fail.",
			},
			"credential": schema.StringAttribute{
				Optional: true,
				Description: "Name of an organisation secret (for example a `forest_organisation_secret`) sent with the sink's auth scheme. " +
					"Never a value. Forest refuses a name that is not a secret of the organisation. Required when the sink kind sends a credential.",
			},
			"projects":     filter("Projects whose events are sent. Empty sends every project's."),
			"environments": filter("Environments whose events are sent. Empty sends every environment's."),
			"event_types": filter("Event types that are sent, such as `deployment.succeeded`. An entry ending in `.*` matches by prefix " +
				"(`deployment.*`); no other wildcard exists. Empty sends every type."),
			"mapping": schema.StringAttribute{
				Required: true,
				Description: "Rhai script that receives `event` and returns a map, an array of maps, or `()` to skip the event. At most 16 KiB. " +
					"Forest compiles it on every change, so a syntax error fails the apply; preview it against real events in Forage.",
			},
			"enabled": schema.BoolAttribute{
				Optional:    true,
				Computed:    true,
				Default:     booldefault.StaticBool(true),
				Description: "A paused sink receives no events.",
			},
			"id": schema.StringAttribute{
				Computed:      true,
				PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()},
				Description:   "Forest's id for the sink; Forage's delivery log is keyed by it.",
			},
			"revision": schema.Int64Attribute{
				Computed:    true,
				Description: "Increments on every change. An update made outside Terraform since the last refresh makes the next apply fail instead of overwriting it.",
			},
		},
	}
}

func setStrings(ctx context.Context, v types.Set, diags *diag.Diagnostics) []string {
	out := []string{}
	if v.IsNull() || v.IsUnknown() {
		return out
	}
	diags.Append(v.ElementsAs(ctx, &out, false)...)
	sort.Strings(out)
	return out
}

func setOf(items []string) types.Set {
	values := make([]attr.Value, 0, len(items))
	for _, i := range items {
		values = append(values, types.StringValue(i))
	}
	return types.SetValueMust(types.StringType, values)
}

func eventSinkFilters(ctx context.Context, m eventSinkModel, diags *diag.Diagnostics) *forestv1.EventSinkFilters {
	return &forestv1.EventSinkFilters{
		Projects:     setStrings(ctx, m.Projects, diags),
		Environments: setStrings(ctx, m.Environments, diags),
		EventTypes:   setStrings(ctx, m.EventTypes, diags),
	}
}

func eventSinkToModel(s *forestv1.EventSink, m *eventSinkModel) {
	m.Organisation = types.StringValue(s.GetOrganisation())
	m.Name = types.StringValue(s.GetName())
	m.Sink = types.StringValue(s.GetSink())
	m.Credential = patternValue(&s.Credential)
	m.Projects = setOf(s.GetFilters().GetProjects())
	m.Environments = setOf(s.GetFilters().GetEnvironments())
	m.EventTypes = setOf(s.GetFilters().GetEventTypes())
	m.Mapping = types.StringValue(s.GetMapping())
	m.Enabled = types.BoolValue(s.GetEnabled())
	m.ID = types.StringValue(s.GetId())
	m.Revision = types.Int64Value(s.GetRevision())
}

func (r *eventSinkResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan eventSinkModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}
	org, err := r.client.org(plan.Organisation.ValueString())
	if err != nil {
		resp.Diagnostics.AddError("Organisation", err.Error())
		return
	}
	filters := eventSinkFilters(ctx, plan, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.EventSinks.CreateEventSink(cctx, &forestv1.CreateEventSinkRequest{
		Organisation: org,
		Name:         plan.Name.ValueString(),
		Definition: &forestv1.EventSinkDefinition{
			Sink:       plan.Sink.ValueString(),
			Credential: plan.Credential.ValueString(),
			Filters:    filters,
			Mapping:    plan.Mapping.ValueString(),
			Enabled:    plan.Enabled.ValueBool(),
		},
	})
	if status.Code(err) == codes.AlreadyExists {
		resp.Diagnostics.AddError("Create event sink", err.Error()+
			"; import it with `terraform import <address> "+org+"/"+plan.Name.ValueString()+"`")
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Create event sink", err.Error())
		return
	}
	eventSinkToModel(out.GetEventSink(), &plan)
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *eventSinkResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state eventSinkModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.EventSinks.GetEventSink(cctx, &forestv1.GetEventSinkRequest{
		Organisation: state.Organisation.ValueString(),
		Lookup:       &forestv1.GetEventSinkRequest_Name{Name: state.Name.ValueString()},
	})
	if isNotFound(err) {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Read event sink", err.Error())
		return
	}
	eventSinkToModel(out.GetEventSink(), &state)
	resp.Diagnostics.Append(resp.State.Set(ctx, state)...)
}

func (r *eventSinkResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state eventSinkModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	filters := eventSinkFilters(ctx, plan, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	sink, credential, mapping, enabled := plan.Sink.ValueString(), plan.Credential.ValueString(), plan.Mapping.ValueString(), plan.Enabled.ValueBool()
	revision := state.Revision.ValueInt64()
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	out, err := r.client.EventSinks.UpdateEventSink(cctx, &forestv1.UpdateEventSinkRequest{
		Organisation:     state.Organisation.ValueString(),
		Name:             state.Name.ValueString(),
		Sink:             &sink,
		Credential:       &credential,
		Filters:          filters,
		Mapping:          &mapping,
		Enabled:          &enabled,
		ExpectedRevision: &revision,
	})
	if status.Code(err) == codes.Aborted {
		resp.Diagnostics.AddError("Update event sink",
			"the event sink changed outside Terraform since it was last read; run `terraform plan` again to see the change")
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Update event sink", err.Error())
		return
	}
	eventSinkToModel(out.GetEventSink(), &plan)
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *eventSinkResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state eventSinkModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cctx, cancel := r.client.call(ctx)
	defer cancel()
	_, err := r.client.EventSinks.DeleteEventSink(cctx, &forestv1.DeleteEventSinkRequest{
		Organisation: state.Organisation.ValueString(), Name: state.Name.ValueString(),
	})
	if err != nil && !isNotFound(err) {
		resp.Diagnostics.AddError("Delete event sink", err.Error())
	}
}

func (r *eventSinkResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	parts, err := splitID(req.ID, 2, "<organisation>/<name>")
	if err != nil {
		resp.Diagnostics.AddError("Import event sink", err.Error())
		return
	}
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("organisation"), parts[0])...)
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("name"), parts[1])...)
}
