use crate::{State, cli::admin::client::GrpcClientState};

#[derive(clap::Parser)]
pub struct AdminCommand {
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Subcommand)]
enum Command {
    Status,
    /// Re-seal organisation secrets under fresh data keys wrapped by the
    /// currently configured key: after a suspected compromise, after moving
    /// to a new KMS key, or to rotate ahead of schedule.
    ResealSecrets {
        /// Only secrets whose data key is at least this many days old; 0 is all.
        #[arg(long, default_value_t = 0)]
        older_than_days: u64,
    },
}

impl AdminCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let client = state.grpc_client();

        match &self.command {
            Command::ResealSecrets { older_than_days } => {
                let cutoff = if *older_than_days == 0 {
                    chrono::DateTime::<chrono::Utc>::MAX_UTC
                } else {
                    chrono::Utc::now() - chrono::Duration::days(i64::try_from(*older_than_days)?)
                };
                let total = state.secret_store.reseal_sealed_before(cutoff).await?;
                println!("re-sealed {total} secrets");
            }
            Command::Status => {
                println!("Testing forest server");
                client
                    .status_get()
                    .await
                    .inspect_err(|e| println!("The forest server is not available\n\n\t{e:#}"))?;

                println!("The forest server is available");
            }
        }

        Ok(())
    }
}

pub mod client {
    use forest_grpc_interface::{GetStatusRequest, status_service_client::StatusServiceClient};
    use tokio::sync::OnceCell;
    use tonic::transport::Channel;

    use crate::State;

    pub struct GrpcClient {
        host: String,
        status_client: OnceCell<StatusServiceClient<Channel>>,
    }

    impl GrpcClient {
        pub async fn status_get(&self) -> anyhow::Result<()> {
            let mut client = self.status_client().await?;

            let resp = client.status(GetStatusRequest {}).await?;
            let _inner = resp.into_inner();

            Ok(())
        }

        async fn status_client(&self) -> anyhow::Result<StatusServiceClient<Channel>> {
            let client = self
                .status_client
                .get_or_try_init(move || async move {
                    let channel = Channel::from_shared(self.host.clone())?.connect().await?;
                    let client = StatusServiceClient::new(channel);

                    Ok::<_, anyhow::Error>(client)
                })
                .await?;

            Ok(client.clone())
        }
    }

    pub trait GrpcClientState {
        fn grpc_client(&self) -> GrpcClient;
    }

    impl GrpcClientState for State {
        fn grpc_client(&self) -> GrpcClient {
            GrpcClient {
                host: self.config.external_host.clone(),
                status_client: OnceCell::new(),
            }
        }
    }
}
