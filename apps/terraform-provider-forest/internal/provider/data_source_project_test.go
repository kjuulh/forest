package provider

import (
	"context"
	"net"
	"testing"

	"github.com/hashicorp/terraform-plugin-go/tfprotov6"
	"github.com/hashicorp/terraform-plugin-go/tftypes"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

type projectLookupServer struct {
	forestv1.UnimplementedReleaseServiceServer
}

func (projectLookupServer) GetProject(_ context.Context, req *forestv1.GetProjectRequest) (*forestv1.GetProjectResponse, error) {
	if req.Project != "same-name" {
		return nil, status.Error(codes.NotFound, "project not found")
	}
	switch req.Organisation {
	case "default-org":
		return &forestv1.GetProjectResponse{ProjectId: "4cd78d78-d50f-420c-8573-2b12d1d62ffa"}, nil
	case "other-org":
		return &forestv1.GetProjectResponse{ProjectId: "bbe8efa0-07fb-4b91-81ba-8897509dd588"}, nil
	case "old-server":
		return &forestv1.GetProjectResponse{}, nil
	default:
		return nil, status.Error(codes.NotFound, "organisation not found")
	}
}

func TestProjectLookupUsesTheSelectedOrganisationAndRequiresAUUID(t *testing.T) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	server := grpc.NewServer()
	forestv1.RegisterReleaseServiceServer(server, projectLookupServer{})
	go server.Serve(listener)
	t.Cleanup(server.Stop)
	t.Setenv("FOREST_SERVER", "http://"+listener.Addr().String())
	t.Setenv("FOREST_TOKEN", "test-token")
	t.Setenv("FOREST_ORGANISATION", "default-org")
	provider, err := accProviders["forest"]()
	if err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	schema, err := provider.GetProviderSchema(ctx, &tfprotov6.GetProviderSchemaRequest{})
	if err != nil {
		t.Fatal(err)
	}
	providerType := schema.Provider.ValueType().(tftypes.Object)
	config := make(map[string]tftypes.Value, len(providerType.AttributeTypes))
	for name, typ := range providerType.AttributeTypes {
		config[name] = tftypes.NewValue(typ, nil)
	}
	configValue, err := tfprotov6.NewDynamicValue(providerType, tftypes.NewValue(providerType, config))
	if err != nil {
		t.Fatal(err)
	}
	configured, err := provider.ConfigureProvider(ctx, &tfprotov6.ConfigureProviderRequest{Config: &configValue})
	if err != nil || len(configured.Diagnostics) != 0 {
		t.Fatalf("configure provider: %+v, %v", configured, err)
	}

	projectType := schema.DataSourceSchemas["forest_project"].ValueType()
	for _, tc := range []struct {
		name, org, project, wantOrg, wantID string
	}{
		{"provider default", "", "same-name", "default-org", "4cd78d78-d50f-420c-8573-2b12d1d62ffa"},
		{"explicit organisation", "other-org", "same-name", "other-org", "bbe8efa0-07fb-4b91-81ba-8897509dd588"},
		{"missing project", "", "missing", "", ""},
		{"missing UUID", "old-server", "same-name", "", ""},
	} {
		t.Run(tc.name, func(t *testing.T) {
			org := tftypes.NewValue(tftypes.String, nil)
			if tc.org != "" {
				org = tftypes.NewValue(tftypes.String, tc.org)
			}
			value, err := tfprotov6.NewDynamicValue(projectType, tftypes.NewValue(projectType, map[string]tftypes.Value{
				"organisation": org,
				"name":         tftypes.NewValue(tftypes.String, tc.project),
				"id":           tftypes.NewValue(tftypes.String, nil),
			}))
			if err != nil {
				t.Fatal(err)
			}
			result, err := provider.ReadDataSource(ctx, &tfprotov6.ReadDataSourceRequest{TypeName: "forest_project", Config: &value})
			if err != nil {
				t.Fatal(err)
			}
			if tc.wantID == "" {
				if len(result.Diagnostics) != 1 || result.Diagnostics[0].Severity != tfprotov6.DiagnosticSeverityError {
					t.Fatalf("unusable project must fail the plan: %+v", result.Diagnostics)
				}
				return
			}
			if len(result.Diagnostics) != 0 {
				t.Fatalf("lookup failed: %+v", result.Diagnostics)
			}
			state, err := result.State.Unmarshal(projectType)
			if err != nil {
				t.Fatal(err)
			}
			var attrs map[string]tftypes.Value
			if err := state.As(&attrs); err != nil {
				t.Fatal(err)
			}
			if !attrs["id"].Equal(tftypes.NewValue(tftypes.String, tc.wantID)) || !attrs["organisation"].Equal(tftypes.NewValue(tftypes.String, tc.wantOrg)) {
				t.Fatalf("lookup returned the wrong project: %v", attrs)
			}
		})
	}
}
