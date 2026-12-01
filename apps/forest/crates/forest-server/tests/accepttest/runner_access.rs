use forest_grpc_interface::runner_service_client::RunnerServiceClient;
use forest_grpc_interface::*;

use crate::accepttest::fixtures::{RUNNER_TOKEN, fixture};

async fn register(bearer: Option<&str>) -> tonic::Result<ServerMessage> {
    let fx = fixture().await.expect("fixture");
    let register = RunnerMessage {
        message: Some(runner_message::Message::Register(RunnerRegister {
            runner_id: format!("accept-runner-{}", uuid::Uuid::now_v7()),
            capabilities: vec![],
            max_concurrent: 1,
        })),
    };
    let mut request = tonic::Request::new(tokio_stream::iter(vec![register]));
    if let Some(bearer) = bearer {
        request
            .metadata_mut()
            .insert("authorization", format!("Bearer {bearer}").parse().unwrap());
    }
    let mut inbound = RunnerServiceClient::new(fx.channel.clone())
        .register_runner(request)
        .await?
        .into_inner();
    Ok(inbound
        .message()
        .await?
        .expect("the server answers a registration"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_runner_with_the_configured_token_registers() {
    let ack = register(Some(RUNNER_TOKEN))
        .await
        .expect("the configured runner token registers");
    assert!(
        matches!(ack.message, Some(server_message::Message::RegisterAck(_))),
        "{ack:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_anonymous_runner_cannot_register() {
    let err = register(None)
        .await
        .expect_err("anyone reaching the port could otherwise take release work");
    assert_eq!(err.code(), tonic::Code::Unauthenticated, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_user_token_is_not_a_runner_token() {
    let fx = fixture().await.expect("fixture");
    let user_token = fx
        .users()
        .register(RegisterRequest {
            username: format!("runner-user-{}", uuid::Uuid::now_v7()),
            email: format!("runner-user-{}@test.com", uuid::Uuid::now_v7()),
            password: "TestPassword123!".into(),
        })
        .await
        .expect("register user")
        .into_inner()
        .tokens
        .expect("tokens")
        .access_token;

    for bearer in [user_token.as_str(), "not-the-runner-token"] {
        let err = register(Some(bearer))
            .await
            .expect_err("only the runner token registers a runner");
        assert_eq!(err.code(), tonic::Code::Unauthenticated, "{err:?}");
    }
}
