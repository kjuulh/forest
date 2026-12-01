use crate::{grpc::GrpcClientState, state::State};

#[derive(clap::Parser)]
pub struct AssertionCommand {
    /// Who the token is for, e.g. canopy-ops.connect.ops
    #[arg(long)]
    audience: String,

    /// Lifetime in seconds; forest clamps it to 30..=300 (default 120)
    #[arg(long, default_value_t = 0)]
    ttl: u32,
}

impl AssertionCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let issued = state
            .grpc_client()
            .issue_assertion(&self.audience, self.ttl)
            .await?;
        println!("{}", issued.token);
        Ok(())
    }
}
