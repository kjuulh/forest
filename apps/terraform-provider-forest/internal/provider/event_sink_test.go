package provider

import (
	"context"
	"reflect"
	"testing"

	"github.com/hashicorp/terraform-plugin-framework/diag"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

func TestAnEventSinkWithoutACredentialHasANullCredentialInState(t *testing.T) {
	var m eventSinkModel
	eventSinkToModel(&forestv1.EventSink{Organisation: "acme", Name: "dash0", Sink: "dash0", Mapping: "#{}"}, &m)

	if !m.Credential.IsNull() {
		t.Fatalf("credential = %v, want null", m.Credential)
	}
	if m.Projects.IsNull() || len(m.Projects.Elements()) != 0 {
		t.Fatalf("projects = %v, want an empty set", m.Projects)
	}
}

func TestEventSinkFiltersRoundTripThroughTheModel(t *testing.T) {
	var m eventSinkModel
	eventSinkToModel(&forestv1.EventSink{
		Credential: "dash0-ingest",
		Filters: &forestv1.EventSinkFilters{
			Environments: []string{"prod", "dev"},
			EventTypes:   []string{"deployment.*"},
		},
	}, &m)
	var diags diag.Diagnostics

	f := eventSinkFilters(context.Background(), m, &diags)

	if diags.HasError() {
		t.Fatal(diags)
	}
	if m.Credential.ValueString() != "dash0-ingest" {
		t.Fatalf("credential = %v", m.Credential)
	}
	if !reflect.DeepEqual(f.GetEnvironments(), []string{"dev", "prod"}) || !reflect.DeepEqual(f.GetEventTypes(), []string{"deployment.*"}) {
		t.Fatalf("filters = %v", f)
	}
	if f.GetProjects() == nil || len(f.GetProjects()) != 0 {
		t.Fatalf("projects = %v, want empty", f.GetProjects())
	}
}
