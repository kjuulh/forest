use std::sync::Arc;

use crate::{
    State,
    destinations::{DestinationIndex, DestinationService},
    services::release_logs_registry::ReleaseLogsRegistryState,
};

#[derive(Clone)]
pub struct DestinationServices {
    services: Arc<Vec<DestinationService>>,
}

impl DestinationServices {
    /// `service` is found before any built-in destination of the same type.
    pub fn with_destination(self, service: DestinationService) -> Self {
        let mut services = vec![service];
        services.extend(self.services.iter().cloned());
        Self {
            services: Arc::new(services),
        }
    }

    pub fn list_indexes(&self) -> Vec<DestinationIndex> {
        self.services.iter().map(|s| s.name()).collect()
    }

    pub fn list_types(&self) -> Vec<forest_models::DestinationType> {
        self.services
            .iter()
            .map(|s| {
                let idx = s.name();
                forest_models::DestinationType {
                    organisation: idx.organisation,
                    name: idx.name,
                    version: idx.version,
                    description: s.description().to_owned(),
                    fields: s.metadata_schema(),
                }
            })
            .collect()
    }

    pub fn get_destination(
        &self,
        organisation: &str,
        name: &str,
        version: usize,
    ) -> Option<&DestinationService> {
        let index = DestinationIndex {
            organisation: organisation.into(),
            name: name.into(),
            version,
        };
        self.services.iter().find(|i| i.name() == index)
    }
}

pub trait DestinationServicesState {
    fn destination_services(&self) -> DestinationServices;
}

impl DestinationServicesState for State {
    fn destination_services(&self) -> DestinationServices {
        let release_logs_registry = self.release_logs_registry();
        DestinationServices {
            services: Arc::new(vec![
                DestinationService::new_flux_v1(self, release_logs_registry.clone()),
                DestinationService::new_kubernetes_v1(release_logs_registry.clone()),
                DestinationService::new_forage_v1(release_logs_registry.clone()),
                DestinationService::new_generic_v1(self, release_logs_registry.clone()),
                DestinationService::new_noop_v1(release_logs_registry.clone()),
                DestinationService::new_terraform_v1(self, release_logs_registry),
            ]),
        }
    }
}
