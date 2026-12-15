use connectrpc::{
    ConnectError, Interceptor, Next, RequestContext,
    interceptor::{
        NextStream, PayloadStream, StreamRequest, StreamResponse, UnaryRequest, UnaryResponse,
    },
};
use forest_domain::identity::Actor;

/// Admits only the deployment-wide platform service account (the nil service-account id), and
/// only to the listed procedures, so a method added later is refused until it is listed.
#[derive(Clone, Copy)]
pub struct PlatformOnly {
    procedures: &'static [&'static str],
    denied: &'static str,
}

impl PlatformOnly {
    pub const fn new(procedures: &'static [&'static str], denied: &'static str) -> Self {
        Self { procedures, denied }
    }

    pub fn actor<'a>(&self, ctx: &'a RequestContext) -> Result<&'a Actor, ConnectError> {
        ctx.extensions()
            .get::<Actor>()
            .ok_or_else(|| ConnectError::unauthenticated("authentication required"))
    }

    pub fn require_platform(
        &self,
        ctx: &RequestContext,
        actor: &Actor,
    ) -> Result<(), ConnectError> {
        if ctx
            .path()
            .is_some_and(|path| self.procedures.contains(&path))
            && matches!(actor, Actor::ServiceAccount { service_account_id } if service_account_id.is_nil())
        {
            Ok(())
        } else {
            Err(ConnectError::permission_denied(self.denied))
        }
    }

    fn admit(&self, ctx: &RequestContext) -> Result<(), ConnectError> {
        self.require_platform(ctx, self.actor(ctx)?)
    }
}

#[connectrpc::async_trait]
impl Interceptor for PlatformOnly {
    async fn intercept_unary(
        &self,
        req: UnaryRequest,
        next: Next<'_>,
    ) -> Result<UnaryResponse, ConnectError> {
        self.admit(&req.ctx)?;
        next.run(req).await
    }

    async fn intercept_streaming(
        &self,
        req: StreamRequest,
        inbound: PayloadStream,
        next: NextStream<'_>,
    ) -> Result<StreamResponse, ConnectError> {
        self.admit(&req.ctx)?;
        next.run(req, inbound).await
    }
}

#[cfg(test)]
mod tests;
