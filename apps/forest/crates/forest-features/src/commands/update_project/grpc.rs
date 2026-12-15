use forest_domain::projects::ProjectFieldUpdate;
use forest_grpc_interface::{UpdateProjectRequest, UpdateProjectResponse};
use forest_grpc_mapping::projects as wire;
use forest_infrastructure::runtime::authorize::audit_visibility_change;
use tonic::{Request, Response, Status};

use super::{UpdateProject, UpdateProjectError};

impl UpdateProject {
    pub async fn grpc(
        &self,
        request: Request<UpdateProjectRequest>,
    ) -> Result<Response<UpdateProjectResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let visibility = req
            .visibility
            .as_deref()
            .map(wire::visibility)
            .transpose()?;

        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;
        if visibility.is_some() {
            self.auth
                .require_visibility_admin(&actor, &req.organisation)
                .await?;
        }

        let record = self
            .handle(
                &req.organisation,
                &req.project,
                ProjectFieldUpdate {
                    readme: req.readme.as_deref(),
                    description: req.description.as_deref(),
                    metadata: req.metadata.map(wire::from_metadata),
                    visibility,
                },
            )
            .await
            .map_err(to_status)?;

        if let Some(visibility) = visibility {
            audit_visibility_change(&actor, &req.organisation, &req.project, visibility.as_str());
        }
        Ok(Response::new(UpdateProjectResponse {
            project: Some(wire::to_proto(record)),
        }))
    }
}

fn to_status(error: UpdateProjectError) -> Status {
    match &error {
        UpdateProjectError::InvalidFields(error) => Status::invalid_argument(error.to_string()),
        UpdateProjectError::NotFound => Status::not_found(error.to_string()),
        UpdateProjectError::Fields(cause) | UpdateProjectError::Presets(cause) => {
            tracing::error!(
                error = %format_args!("{cause:#}"),
                operation = %error,
                "project update failed"
            );
            Status::internal(error.to_string())
        }
    }
}
