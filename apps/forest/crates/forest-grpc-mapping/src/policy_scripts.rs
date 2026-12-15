use forest_grpc_interface::{
    GetPolicyScriptResponse, PolicyScript, PolicyScriptVersion as WireVersion,
};
use forest_persistence::repositories::policy_scripts::{
    PolicyScriptRecord, PolicyScriptVersion, PolicyScriptsError,
};
use tonic::Status;

pub fn to_proto(r: PolicyScriptRecord) -> PolicyScript {
    PolicyScript {
        organisation: r.organisation,
        name: r.name,
        version: r.version,
        hash: r.hash,
        status: r.status,
        published_at: r.published_at.to_rfc3339(),
        published_by: r.published_by,
        retired_at: r.retired_at.map(|t| t.to_rfc3339()).unwrap_or_default(),
        retired_by: r.retired_by.unwrap_or_default(),
    }
}

/// The one response that carries two stored shapes: the policy and the version asked for.
pub fn get_response(
    record: PolicyScriptRecord,
    version: PolicyScriptVersion,
) -> GetPolicyScriptResponse {
    GetPolicyScriptResponse {
        version: Some(WireVersion {
            organisation: record.organisation.clone(),
            name: record.name.clone(),
            version: version.version,
            hash: version.hash,
            script: version.script,
            published_at: version.published_at.to_rfc3339(),
            published_by: version.published_by,
        }),
        policy_script: Some(to_proto(record)),
    }
}

pub fn to_status(e: PolicyScriptsError) -> Status {
    match e {
        PolicyScriptsError::Invalid(m) => Status::invalid_argument(m),
        PolicyScriptsError::NotFound(_) => Status::not_found(e.to_string()),
        PolicyScriptsError::Conflict => Status::aborted(e.to_string()),
        PolicyScriptsError::Internal(e) => {
            tracing::error!("policy scripts: {e:#}");
            Status::internal("policy script store failure")
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use forest_persistence::repositories::organisations::OrganisationError;
    use tonic::Code;

    use super::*;

    /// Every error variant, on the wire. The codes and the wording are what clients and the
    /// acceptance tests rely on, so a change has to be deliberate.
    #[test]
    fn every_error_variant_keeps_its_status() {
        let cases = [
            (
                PolicyScriptsError::Invalid("a policy name is 1-63 characters".into()),
                Code::InvalidArgument,
                "a policy name is 1-63 characters",
            ),
            (
                PolicyScriptsError::missing("image-only"),
                Code::NotFound,
                "policy script 'image-only' not found",
            ),
            (
                PolicyScriptsError::missing_version("image-only", 3),
                Code::NotFound,
                "version 3 of policy script 'image-only' not found",
            ),
            (
                PolicyScriptsError::from(OrganisationError::NotFound("acme".into())),
                Code::NotFound,
                "organisation acme not found",
            ),
            (
                PolicyScriptsError::Conflict,
                Code::Aborted,
                "the policy script changed while this request ran; retry it",
            ),
            (
                PolicyScriptsError::Internal(anyhow::anyhow!("the database is gone")),
                Code::Internal,
                "policy script store failure",
            ),
        ];
        for (error, code, message) in cases {
            let status = to_status(error);
            assert_eq!((status.code(), status.message()), (code, message));
        }
    }

    /// A stored record, on the wire: the field mapping and the timestamp format both matter,
    /// because a client parses them.
    #[test]
    fn a_record_keeps_its_wire_message() {
        let published_at: DateTime<chrono::Utc> = "2026-12-03T12:00:00Z".parse().unwrap();
        let record = PolicyScriptRecord {
            organisation: "acme".into(),
            name: "image-only".into(),
            version: 2,
            hash: "ab".repeat(32),
            status: "retired".into(),
            published_at,
            published_by: "alice".into(),
            retired_at: Some(published_at),
            retired_by: Some("bob".into()),
        };

        assert_eq!(
            to_proto(record),
            PolicyScript {
                organisation: "acme".into(),
                name: "image-only".into(),
                version: 2,
                hash: "ab".repeat(32),
                status: "retired".into(),
                published_at: "2026-12-03T12:00:00+00:00".into(),
                published_by: "alice".into(),
                retired_at: "2026-12-03T12:00:00+00:00".into(),
                retired_by: "bob".into(),
            }
        );
    }
}
