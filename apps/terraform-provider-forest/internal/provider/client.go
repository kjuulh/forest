package provider

import (
	"context"
	"crypto/tls"
	"fmt"
	"net/url"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/status"

	forestv1 "github.com/understory-io/forest/apps/terraform-provider-forest/internal/forestpb/forest/v1"
)

const callTimeout = 30 * time.Second

type Client struct {
	conn         *grpc.ClientConn
	token        string
	organisation string

	Environments  forestv1.EnvironmentServiceClient
	Destinations  forestv1.DestinationServiceClient
	Triggers      forestv1.TriggerServiceClient
	Pipelines     forestv1.ReleasePipelineServiceClient
	Policies      forestv1.PolicyServiceClient
	OrgRules      forestv1.OrgRuleSetServiceClient
	Organisations forestv1.OrganisationServiceClient
	Users         forestv1.UsersServiceClient
	Secrets       forestv1.SecretServiceClient
	EventSinks    forestv1.EventSinkServiceClient
	releases      forestv1.ReleaseServiceClient
}

// dialTarget turns a server URL into a gRPC target and transport: https
// gets TLS, http is plaintext and is meant for local servers.
func dialTarget(server string) (string, credentials.TransportCredentials, error) {
	u, err := url.Parse(server)
	if err != nil || u.Host == "" {
		return "", nil, fmt.Errorf("server %q must be a URL such as https://api.forest.understory.sh", server)
	}
	switch u.Scheme {
	case "https":
		host := u.Host
		if u.Port() == "" {
			host += ":443"
		}
		return host, credentials.NewTLS(&tls.Config{MinVersion: tls.VersionTLS12}), nil
	case "http":
		host := u.Host
		if u.Port() == "" {
			host += ":80"
		}
		return host, insecure.NewCredentials(), nil
	default:
		return "", nil, fmt.Errorf("server %q must use https:// (or http:// for a local server)", server)
	}
}

func NewClient(server, token, organisation string) (*Client, error) {
	target, creds, err := dialTarget(server)
	if err != nil {
		return nil, err
	}
	conn, err := grpc.NewClient(target, grpc.WithTransportCredentials(creds))
	if err != nil {
		return nil, fmt.Errorf("connect to %s: %w", server, err)
	}
	return &Client{
		conn:          conn,
		token:         token,
		organisation:  organisation,
		Environments:  forestv1.NewEnvironmentServiceClient(conn),
		Destinations:  forestv1.NewDestinationServiceClient(conn),
		Triggers:      forestv1.NewTriggerServiceClient(conn),
		Pipelines:     forestv1.NewReleasePipelineServiceClient(conn),
		Policies:      forestv1.NewPolicyServiceClient(conn),
		OrgRules:      forestv1.NewOrgRuleSetServiceClient(conn),
		Organisations: forestv1.NewOrganisationServiceClient(conn),
		Users:         forestv1.NewUsersServiceClient(conn),
		Secrets:       forestv1.NewSecretServiceClient(conn),
		EventSinks:    forestv1.NewEventSinkServiceClient(conn),
		releases:      forestv1.NewReleaseServiceClient(conn),
	}, nil
}

// call returns a context carrying the bearer token and a per-call deadline.
func (c *Client) call(ctx context.Context) (context.Context, context.CancelFunc) {
	ctx, cancel := context.WithTimeout(ctx, callTimeout)
	return metadata.AppendToOutgoingContext(ctx, "authorization", "Bearer "+c.token), cancel
}

func (c *Client) org(override string) (string, error) {
	if override != "" {
		return override, nil
	}
	if c.organisation != "" {
		return c.organisation, nil
	}
	return "", fmt.Errorf("no organisation: set `organisation` on the resource or the provider")
}

func isNotFound(err error) bool {
	return status.Code(err) == codes.NotFound
}

func (c *Client) organisationID(ctx context.Context, name string) (string, error) {
	cctx, cancel := c.call(ctx)
	defer cancel()
	resp, err := c.Organisations.GetOrganisation(cctx, &forestv1.GetOrganisationRequest{
		Identifier: &forestv1.GetOrganisationRequest_Name{Name: name},
	})
	if err != nil {
		return "", fmt.Errorf("look up organisation %q: %w", name, err)
	}
	return resp.GetOrganisation().GetOrganisationId(), nil
}
