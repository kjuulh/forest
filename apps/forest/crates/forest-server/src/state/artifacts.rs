use forest_features::{
    commands::{
        begin_upload_artifact::BeginUploadArtifact, commit_artifact::CommitArtifact,
        upload_artifact::UploadArtifact,
    },
    queries::{
        get_artifact_files::GetArtifactFiles, get_artifact_spec::GetArtifactSpec,
        get_stored_artifact::StoredArtifactFiles,
    },
};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::artifacts::{Artifacts, PgArtifacts};

use crate::grpc::authorize::ServerAuthorizer;

use super::State;

pub(crate) struct ArtifactFeatures {
    pub begin_upload_artifact: BeginUploadArtifact,
    pub upload_artifact: UploadArtifact,
    pub commit_artifact: CommitArtifact,
    pub get_artifact_spec: GetArtifactSpec,
    pub get_artifact_files: GetArtifactFiles,
}

pub trait StoredArtifactFilesState {
    fn stored_artifact_files(&self) -> StoredArtifactFiles;
}

impl StoredArtifactFilesState for State {
    fn stored_artifact_files(&self) -> StoredArtifactFiles {
        StoredArtifactFiles::new(self.artifact_repository(), self.artifact_objects.clone())
    }
}

pub(crate) trait ArtifactFeaturesState {
    fn artifact_features(&self) -> ArtifactFeatures;
}

impl ArtifactFeaturesState for State {
    fn artifact_features(&self) -> ArtifactFeatures {
        let artifacts = self.artifact_repository();
        let files = StoredArtifactFiles::new(artifacts.clone(), self.artifact_objects.clone());
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        ArtifactFeatures {
            begin_upload_artifact: BeginUploadArtifact::new(artifacts.clone(), auth.clone()),
            upload_artifact: UploadArtifact::new(artifacts.clone(), self.artifact_objects.clone()),
            commit_artifact: CommitArtifact::new(artifacts),
            get_artifact_spec: GetArtifactSpec::new(files.clone(), auth.clone()),
            get_artifact_files: GetArtifactFiles::new(files, auth),
        }
    }
}

impl State {
    fn artifact_repository(&self) -> Artifacts {
        Artifacts::new(PgArtifacts::new(self.db.clone()))
    }
}
