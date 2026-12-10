package provider

import (
	"context"
	"fmt"
	"net/url"
	"os"
	"strings"
	"sync"
	"testing"

	"github.com/google/uuid"
	"github.com/hashicorp/terraform-plugin-framework/providerserver"
	"github.com/hashicorp/terraform-plugin-go/tfprotov6"
	"github.com/hashicorp/terraform-plugin-testing/terraform"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

var accProviders = map[string]func() (tfprotov6.ProviderServer, error){
	"forest": providerserver.NewProtocol6WithError(New("test")()),
}

type accFixture struct {
	Organisation string
	Project      string
	OtherUser    string
	token        string
	userToken    string
}

var (
	accOnce sync.Once
	acc     accFixture
	accErr  error
)

// accPreCheck bootstraps a fresh user, organisation, project and app token
// on the test server. It refuses anything but a local server: it registers
// users and creates organisations.
func accPreCheck(t *testing.T) accFixture {
	t.Helper()
	if os.Getenv("TF_ACC") == "" {
		t.Skip("set TF_ACC=1 and run `mise run acc` for acceptance tests")
	}
	server := os.Getenv("FOREST_SERVER")
	u, err := url.Parse(server)
	if err != nil || (u.Hostname() != "127.0.0.1" && u.Hostname() != "localhost") {
		t.Fatalf("acceptance tests run only against a local forest-server; FOREST_SERVER=%q", server)
	}
	accOnce.Do(func() { acc, accErr = bootstrap(server) })
	if accErr != nil {
		t.Fatalf("bootstrap: %v", accErr)
	}
	t.Setenv("FOREST_TOKEN", acc.token)
	t.Setenv("FOREST_ORGANISATION", acc.Organisation)
	return acc
}

func bootstrap(server string) (accFixture, error) {
	ctx := context.Background()
	anon, err := NewClient(server, "", "")
	if err != nil {
		return accFixture{}, err
	}
	register := func(prefix string) (*forestv1.RegisterResponse, error) {
		name := prefix + strings.ReplaceAll(uuid.NewString(), "-", "")[:12]
		cctx, cancel := anon.call(ctx)
		defer cancel()
		return anon.Users.Register(cctx, &forestv1.RegisterRequest{
			Username: name, Email: name + "@example.com", Password: "Acceptance-Test-123!",
		})
	}
	owner, err := register("tfacc")
	if err != nil {
		return accFixture{}, fmt.Errorf("register: %w", err)
	}
	other, err := register("tfmember")
	if err != nil {
		return accFixture{}, fmt.Errorf("register second user: %w", err)
	}

	user, err := NewClient(server, owner.GetTokens().GetAccessToken(), "")
	if err != nil {
		return accFixture{}, err
	}
	f := accFixture{
		Organisation: "tfacc-" + strings.ReplaceAll(uuid.NewString(), "-", "")[:12],
		Project:      "tfacc-project",
		OtherUser:    other.GetUser().GetUsername(),
	}
	cctx, cancel := user.call(ctx)
	defer cancel()
	if _, err := user.Organisations.CreateOrganisation(cctx, &forestv1.CreateOrganisationRequest{Name: f.Organisation}); err != nil {
		return f, fmt.Errorf("create organisation: %w", err)
	}
	releases := forestv1.NewReleaseServiceClient(user.conn)
	if _, err := releases.CreateProject(cctx, &forestv1.CreateProjectRequest{Organisation: f.Organisation, Project: f.Project}); err != nil {
		return f, fmt.Errorf("create project: %w", err)
	}
	orgID, err := user.organisationID(ctx, f.Organisation)
	if err != nil {
		return f, err
	}
	apps := forestv1.NewAppServiceClient(user.conn)
	app, err := apps.CreateApp(cctx, &forestv1.CreateAppRequest{OrganisationId: orgID, Name: "terraform"})
	if err != nil {
		return f, fmt.Errorf("create app: %w", err)
	}
	tok, err := apps.CreateAppToken(cctx, &forestv1.CreateAppTokenRequest{AppId: app.GetApp().GetAppId(), Name: "acc"})
	if err != nil {
		return f, fmt.Errorf("create app token: %w", err)
	}
	f.token = tok.GetRawToken()
	f.userToken = owner.GetTokens().GetAccessToken()
	return f, nil
}

// adminClient talks to the test server as the bootstrap app, for changing
// things behind Terraform's back.
func adminClient(t *testing.T) *Client {
	t.Helper()
	c, err := NewClient(os.Getenv("FOREST_SERVER"), acc.token, acc.Organisation)
	if err != nil {
		t.Fatal(err)
	}
	return c
}

// stateNeverContains fails if any attribute in state holds the value.
func stateNeverContains(value string) func(*terraform.State) error {
	return func(s *terraform.State) error {
		for name, rs := range s.RootModule().Resources {
			for k, v := range rs.Primary.Attributes {
				if strings.Contains(v, value) {
					return fmt.Errorf("%s.%s holds the secret value", name, k)
				}
			}
		}
		return nil
	}
}

func accName(prefix string) string {
	return prefix + "-" + strings.ReplaceAll(uuid.NewString(), "-", "")[:8]
}
