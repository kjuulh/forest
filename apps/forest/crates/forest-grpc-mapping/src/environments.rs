use anyhow::Context;
use forest_grpc_interface::{Environment, get_environment_request::Identifier};
use forest_persistence::repositories::environments::{
    EnvironmentLookup, EnvironmentRecord, EnvironmentsError,
};
use tonic::Status;
use uuid::Uuid;

pub fn to_proto(record: EnvironmentRecord) -> Environment {
    Environment {
        id: record.id.to_string(),
        organisation: record.organisation,
        name: record.name,
        description: record.description,
        sort_order: record.sort_order,
        created_at: record.created_at.to_rfc3339(),
    }
}

#[allow(clippy::result_large_err)]
pub fn parse_id(id: &str) -> Result<Uuid, Status> {
    id.parse().context("invalid id").map_err(internal)
}

#[allow(clippy::result_large_err)]
pub fn lookup(identifier: Option<Identifier>) -> Result<EnvironmentLookup, Status> {
    match identifier
        .context("identifier is required")
        .map_err(internal)?
    {
        Identifier::Id(id) => parse_id(&id).map(EnvironmentLookup::Id),
        Identifier::Lookup(lookup) => Ok(EnvironmentLookup::Name {
            organisation: lookup.organisation,
            name: lookup.name,
        }),
    }
}

pub fn to_status(error: EnvironmentsError, operation: &'static str) -> Status {
    match error {
        EnvironmentsError::MissingOnGet => internal(error.into()),
        EnvironmentsError::NotFound => Status::not_found(error.to_string()),
        EnvironmentsError::OwnershipLookup(error) => {
            tracing::error!("authz: {error}");
            Status::internal(operation)
        }
        EnvironmentsError::Internal(error) => internal(error.context(operation)),
    }
}

fn internal(error: anyhow::Error) -> Status {
    tracing::error!(error = %error, "grpc internal error: {error:#}");
    Status::internal(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tonic::Code;

    #[test]
    fn absent_environment_is_internal_on_get_but_not_found_on_mutation_lookup() {
        let get = to_status(EnvironmentsError::MissingOnGet, "get environment");
        let mutation = to_status(EnvironmentsError::NotFound, "lookup failed");
        assert_eq!(
            (get.code(), get.message()),
            (Code::Internal, "environment not found")
        );
        assert_eq!(
            (mutation.code(), mutation.message()),
            (Code::NotFound, "environment not found")
        );
    }

    #[test]
    fn malformed_lookup_and_write_failure_keep_the_original_messages() {
        let missing = lookup(None).err().expect("missing identifier");
        let invalid = parse_id("not-a-uuid").unwrap_err();
        let write = to_status(
            anyhow::anyhow!("duplicate key").into(),
            "create environment",
        );

        assert_eq!(
            (missing.code(), missing.message()),
            (Code::Internal, "identifier is required")
        );
        assert_eq!(
            (invalid.code(), invalid.message()),
            (Code::Internal, "invalid id")
        );
        assert_eq!(
            (write.code(), write.message()),
            (Code::Internal, "create environment")
        );
    }

    #[test]
    fn environment_wire_record_keeps_optional_description_and_rfc3339_time() {
        let record = to_proto(EnvironmentRecord {
            id: Uuid::nil(),
            organisation: "org".into(),
            name: "production".into(),
            description: None,
            sort_order: -2,
            created_at: "2026-12-17T01:02:03.456Z".parse().unwrap(),
        });
        assert_eq!(
            record,
            Environment {
                id: "00000000-0000-0000-0000-000000000000".into(),
                organisation: "org".into(),
                name: "production".into(),
                description: None,
                sort_order: -2,
                created_at: "2026-12-17T01:02:03.456+00:00".into(),
            }
        );
    }
}
