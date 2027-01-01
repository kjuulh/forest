//! Token validation and refresh over a separate, unauthenticated channel.

use std::sync::Arc;

use anyhow::Context as AnyhowContext;
use forest_grpc_interface::{
    RefreshTokenRequest, TokenInfoRequest, users_service_client::UsersServiceClient,
};
use tokio::sync::OnceCell;
use tonic::transport::{Channel, ClientTlsConfig};

use crate::user_state::{UserState, UserStateLoader, compute_refresh_after};

pub(super) async fn validate_token(
    host: &str,
    channel: &Arc<OnceCell<Channel>>,
    access_token: &str,
) -> anyhow::Result<()> {
    let ch = get_or_connect(host, channel).await?;
    let mut client = UsersServiceClient::new(ch);

    let mut request = tonic::Request::new(TokenInfoRequest {});
    request.metadata_mut().insert(
        "authorization",
        format!("Bearer {}", access_token)
            .parse()
            .context("invalid token header value")?,
    );

    client
        .token_info(request)
        .await
        .context("token validation")?;

    Ok(())
}

async fn get_or_connect(host: &str, channel: &Arc<OnceCell<Channel>>) -> anyhow::Result<Channel> {
    let ch = channel
        .get_or_try_init(|| async {
            Channel::from_shared(host.to_owned())
                .context("invalid host")?
                .tls_config(ClientTlsConfig::new().with_enabled_roots())
                .context("tls config")?
                .connect()
                .await
                .context("connect for refresh")
        })
        .await?
        .clone();
    Ok(ch)
}

pub(super) async fn do_refresh(
    host: &str,
    refresh_channel: &Arc<OnceCell<Channel>>,
    loader: &UserStateLoader,
    current: &UserState,
    file_lock: &std::fs::File,
) -> anyhow::Result<UserState> {
    let channel = get_or_connect(host, refresh_channel).await?;

    let mut client = UsersServiceClient::new(channel);

    let resp = client
        .refresh_token(RefreshTokenRequest {
            refresh_token: current.refresh_access.clone(),
        })
        .await
        .context("refresh token RPC")?;

    let tokens = resp
        .into_inner()
        .tokens
        .context("no tokens in refresh response")?;

    let now = chrono::Utc::now().timestamp();
    let refresh_after = compute_refresh_after(now, tokens.expires_in_seconds);

    let new_state = UserState {
        user_id: current.user_id.clone(),
        username: current.username.clone(),
        emails: current.emails.clone(),
        access_token: tokens.access_token,
        refresh_access: tokens.refresh_token,
        refresh_after: Some(refresh_after),
    };

    loader.write_locked(&new_state, file_lock).await?;

    tracing::debug!("tokens refreshed successfully");

    Ok(new_state)
}
