use forest_features::commands::{
    abort_component_upload::AbortComponentUpload, begin_component_upload::BeginComponentUpload,
    commit_component_upload::CommitComponentUpload,
    publish_component_manifest::PublishComponentManifest,
    unpublish_component_version::UnpublishComponentVersion,
    upload_component_binary::UploadComponentBinary, upload_component_file::UploadComponentFile,
};
use forest_features::queries::{
    download_binary::DownloadBinary,
    get_component::GetComponent,
    get_component_detail::{ComponentDetails, GetComponentDetail},
    get_component_files::GetComponentFiles,
    get_component_manifest::GetComponentManifest,
    get_component_version::GetComponentVersion,
    get_components::GetComponents,
    get_public_component_detail::GetPublicComponentDetail,
    get_public_component_manifest::GetPublicComponentManifest,
    list_component_versions::ListComponentVersions,
    list_org_tools::ListOrgTools,
    search_components::SearchComponents,
    search_public_components::SearchPublicComponents,
};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::{
    registry::{PgRegistryReads, RegistryReads},
    registry_writes::{PgRegistryWrites, RegistryWrites},
};
use forest_pipeline::CommandPipeline;

use crate::grpc::authorize::ServerAuthorizer;

use super::State;

pub(crate) struct RegistryFeatures {
    pub begin_upload: BeginComponentUpload,
    pub upload_file: UploadComponentFile,
    pub commit_upload: CommitComponentUpload,
    pub abort_upload: AbortComponentUpload,
    pub unpublish_version: UnpublishComponentVersion,
    pub publish_manifest: PublishComponentManifest,
    pub upload_binary: UploadComponentBinary,
    pub get_components: GetComponents,
    pub get_component: GetComponent,
    pub get_component_version: GetComponentVersion,
    pub get_component_files: GetComponentFiles,
    pub download_binary: DownloadBinary,
    pub get_component_manifest: GetComponentManifest,
    pub list_component_versions: ListComponentVersions,
    pub list_org_tools: ListOrgTools,
    pub search_components: SearchComponents,
    pub get_component_detail: GetComponentDetail,
    pub search_public_components: SearchPublicComponents,
    pub get_public_component_detail: GetPublicComponentDetail,
    pub get_public_component_manifest: GetPublicComponentManifest,
}

pub(crate) trait RegistryFeaturesState {
    fn registry_features(&self) -> RegistryFeatures;
}

impl RegistryFeaturesState for State {
    fn registry_features(&self) -> RegistryFeatures {
        let reads = RegistryReads::new(PgRegistryReads::new(self.db.clone()));
        let writes = RegistryWrites::new(PgRegistryWrites::new(self.db.clone()));
        let pipeline = CommandPipeline::new(self.event_store.clone());
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        let objects = self.object_store.clone();
        let details = ComponentDetails::new(reads.clone(), objects.clone());
        RegistryFeatures {
            begin_upload: BeginComponentUpload::new(pipeline.clone(), auth.clone()),
            upload_file: UploadComponentFile::new(
                pipeline.clone(),
                writes.clone(),
                objects.clone(),
                auth.clone(),
            ),
            commit_upload: CommitComponentUpload::new(
                pipeline.clone(),
                writes.clone(),
                objects.clone(),
                auth.clone(),
            ),
            abort_upload: AbortComponentUpload::new(pipeline.clone(), writes.clone(), auth.clone()),
            unpublish_version: UnpublishComponentVersion::new(pipeline.clone(), auth.clone()),
            publish_manifest: PublishComponentManifest::new(pipeline, writes.clone(), auth.clone()),
            upload_binary: UploadComponentBinary::new(writes, objects.clone(), auth.clone()),
            get_components: GetComponents::new(auth.clone()),
            get_component: GetComponent::new(reads.clone(), auth.clone()),
            get_component_version: GetComponentVersion::new(reads.clone(), auth.clone()),
            get_component_files: GetComponentFiles::new(
                reads.clone(),
                objects.clone(),
                auth.clone(),
            ),
            download_binary: DownloadBinary::new(reads.clone(), objects, auth.clone()),
            get_component_manifest: GetComponentManifest::new(reads.clone(), auth.clone()),
            list_component_versions: ListComponentVersions::new(reads.clone(), auth.clone()),
            list_org_tools: ListOrgTools::new(reads.clone(), auth.clone()),
            search_components: SearchComponents::new(reads.clone(), auth.clone()),
            get_component_detail: GetComponentDetail::new(details.clone(), auth.clone()),
            search_public_components: SearchPublicComponents::new(reads.clone()),
            get_public_component_detail: GetPublicComponentDetail::new(details, auth.clone()),
            get_public_component_manifest: GetPublicComponentManifest::new(reads, auth),
        }
    }
}
