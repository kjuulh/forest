mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;

#[derive(Clone)]
pub struct GetComponents {
    auth: Authorizer,
}

impl GetComponents {
    pub fn new(auth: Authorizer) -> Self {
        Self { auth }
    }
}
