use forest_domain::destinations::{Destination, DestinationType, MetadataFieldSchema};

pub fn destination_to_proto(value: Destination) -> forest_grpc_interface::Destination {
    let (metadata, sensitive_keys) = value.partition_metadata();

    forest_grpc_interface::Destination {
        organisation: value.organisation,
        name: value.name,
        environment: value.environment,
        r#type: Some(destination_type_to_proto(value.destination_type)),
        metadata,
        sensitive_keys,
    }
}

fn metadata_field_to_proto(
    value: MetadataFieldSchema,
) -> forest_grpc_interface::MetadataFieldSchema {
    forest_grpc_interface::MetadataFieldSchema {
        name: value.name,
        label: value.label,
        description: value.description,
        required: value.required,
        field_type: value.field_type,
        default_value: value.default_value,
        sensitive: value.sensitive,
    }
}

fn metadata_field_from_proto(
    value: forest_grpc_interface::MetadataFieldSchema,
) -> MetadataFieldSchema {
    MetadataFieldSchema {
        name: value.name,
        label: value.label,
        description: value.description,
        required: value.required,
        field_type: value.field_type,
        default_value: value.default_value,
        sensitive: value.sensitive,
    }
}

pub fn destination_type_to_proto(value: DestinationType) -> forest_grpc_interface::DestinationType {
    forest_grpc_interface::DestinationType {
        organisation: value.organisation,
        name: value.name,
        version: value.version as u64,
        description: value.description,
        fields: value
            .fields
            .into_iter()
            .map(metadata_field_to_proto)
            .collect(),
    }
}

pub fn destination_type_from_proto(
    value: forest_grpc_interface::DestinationType,
) -> DestinationType {
    DestinationType {
        organisation: value.organisation,
        name: value.name,
        version: value.version as usize,
        description: value.description,
        fields: value
            .fields
            .into_iter()
            .map(metadata_field_from_proto)
            .collect(),
    }
}
