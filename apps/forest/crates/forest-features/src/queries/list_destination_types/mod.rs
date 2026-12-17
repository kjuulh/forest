mod grpc;

use forest_domain::destinations::DestinationType;
use forest_infrastructure::ports::destinations::DestinationRuntime;

#[derive(Clone)]
pub struct ListDestinationTypes {
    runtime: DestinationRuntime,
}

impl ListDestinationTypes {
    pub fn new(runtime: DestinationRuntime) -> Self {
        Self { runtime }
    }

    pub fn handle(&self) -> Vec<DestinationType> {
        self.runtime.list_types()
    }
}
