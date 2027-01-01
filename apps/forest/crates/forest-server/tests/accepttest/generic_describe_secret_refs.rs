//! A forest/generic destination whose `provider_token` is a `secret://`
//! reference: creating, updating and listing it ask the provider's `Describe`
//! with the secret's value, not the reference text. Before the fix the
//! provider saw `Bearer secret://…`, so create and update failed and list
//! withheld every metadata key.

use std::{collections::HashMap, pin::Pin, time::Duration};

use forest_grpc_interface::provider::{
    DescribeRequest, DescribeResponse, ExecuteEvent, ExecuteRequest,
    destination_provider_server::{DestinationProvider, DestinationProviderServer},
};
use forest_grpc_interface::{DestinationType, UpdateDestinationRequest};
use futures::Stream;

use crate::accepttest::destination_secret_references::{an_org, authed};

const PROVIDER_TOKEN: &str = "fake-provider-bearer-0123456789abcdef";

/// Answers `Describe` only for the real bearer token.
struct StrictProvider;

#[tonic::async_trait]
impl DestinationProvider for StrictProvider {
    async fn describe(
        &self,
        request: tonic::Request<DescribeRequest>,
    ) -> Result<tonic::Response<DescribeResponse>, tonic::Status> {
        let expected = format!("Bearer {PROVIDER_TOKEN}");
        let given = request
            .metadata()
            .get("authorization")
            .and_then(|v| v.to_str().ok());
        if given != Some(expected.as_str()) {
            return Err(tonic::Status::unauthenticated("wrong provider token"));
        }
        Ok(tonic::Response::new(DescribeResponse {
            description: "strict provider".into(),
            fields: vec![],
            supports_plan: false,
            type_name: String::new(),
        }))
    }

    type ExecuteStream =
        Pin<Box<dyn Stream<Item = Result<ExecuteEvent, tonic::Status>> + Send + 'static>>;

    async fn execute(
        &self,
        _request: tonic::Request<ExecuteRequest>,
    ) -> Result<tonic::Response<Self::ExecuteStream>, tonic::Status> {
        Err(tonic::Status::unimplemented("not used"))
    }
}

async fn start_provider() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(DestinationProviderServer::new(StrictProvider))
            .serve(addr)
            .await
            .ok();
    });
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    unsafe {
        std::env::set_var(
            forest_server::destinations::genericv1::ALLOWED_HOSTS_ENV,
            "127.0.0.1",
        );
    }
    format!("http://{addr}")
}

fn generic_type() -> DestinationType {
    DestinationType {
        organisation: "forest".into(),
        name: "generic".into(),
        version: 1,
        description: String::new(),
        fields: vec![],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_referenced_provider_token_reaches_describe_as_its_value() {
    let org = an_org().await;
    let url = start_provider().await;
    org.set_secret("provider-token", PROVIDER_TOKEN).await;
    let reference = format!("secret://{}/provider-token", org.name);
    let metadata = HashMap::from([
        ("provider_url".to_string(), url),
        ("provider_token".to_string(), reference.clone()),
        ("region".to_string(), "eu".to_string()),
    ]);

    org.create_destination("generic-ref", generic_type(), metadata, vec![])
        .await
        .expect("create authenticates to Describe with the secret's value");

    org.fx
        .destinations()
        .update_destination(authed(
            &org.admin,
            UpdateDestinationRequest {
                organisation: org.name.clone(),
                name: "generic-ref".into(),
                metadata: HashMap::from([("zone".to_string(), "a".to_string())]),
                merge_metadata: true,
                ..Default::default()
            },
        ))
        .await
        .expect("update authenticates to Describe with the secret's value");

    let listed = org.destination("generic-ref").await;
    assert!(
        !listed.sensitive_keys.contains(&"region".to_string()),
        "list reached the provider, so ordinary keys stay visible: {:?}",
        listed.sensitive_keys
    );
    assert_eq!(listed.metadata.get("region").map(String::as_str), Some("eu"));
    assert_eq!(
        listed.metadata.get("provider_token"),
        Some(&reference),
        "the stored metadata keeps the reference"
    );
}
