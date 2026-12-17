use forest_grpc_interface::{organisation_service_server::OrganisationService, *};
use tonic::{Request, Response, Status};

use crate::state::OrganisationFeatures;

pub struct OrganisationsServer {
    pub features: OrganisationFeatures,
}

#[async_trait::async_trait]
impl OrganisationService for OrganisationsServer {
    async fn create_organisation(
        &self,
        request: Request<CreateOrganisationRequest>,
    ) -> Result<Response<CreateOrganisationResponse>, Status> {
        self.features.create_organisation.grpc(request).await
    }

    async fn get_organisation(
        &self,
        request: Request<GetOrganisationRequest>,
    ) -> Result<Response<GetOrganisationResponse>, Status> {
        self.features.get_organisation.grpc(request).await
    }

    async fn search_organisations(
        &self,
        request: Request<SearchOrganisationsRequest>,
    ) -> Result<Response<SearchOrganisationsResponse>, Status> {
        self.features.search_organisations.grpc(request).await
    }

    async fn list_my_organisations(
        &self,
        request: Request<ListMyOrganisationsRequest>,
    ) -> Result<Response<ListMyOrganisationsResponse>, Status> {
        self.features.list_my_organisations.grpc(request).await
    }

    async fn add_member(
        &self,
        request: Request<AddMemberRequest>,
    ) -> Result<Response<AddMemberResponse>, Status> {
        self.features.add_member.grpc(request).await
    }

    async fn remove_member(
        &self,
        request: Request<RemoveMemberRequest>,
    ) -> Result<Response<RemoveMemberResponse>, Status> {
        self.features.remove_member.grpc(request).await
    }

    async fn update_member_role(
        &self,
        request: Request<UpdateMemberRoleRequest>,
    ) -> Result<Response<UpdateMemberRoleResponse>, Status> {
        self.features.update_member_role.grpc(request).await
    }

    async fn set_organisation_visibility(
        &self,
        request: Request<SetOrganisationVisibilityRequest>,
    ) -> Result<Response<SetOrganisationVisibilityResponse>, Status> {
        self.features
            .set_organisation_visibility
            .grpc(request)
            .await
    }

    async fn get_visibility(
        &self,
        request: Request<GetVisibilityRequest>,
    ) -> Result<Response<GetVisibilityResponse>, Status> {
        self.features.get_visibility.grpc(request).await
    }

    async fn list_members(
        &self,
        request: Request<ListMembersRequest>,
    ) -> Result<Response<ListMembersResponse>, Status> {
        self.features.list_members.grpc(request).await
    }

    async fn add_allowed_domain(
        &self,
        request: Request<AddAllowedDomainRequest>,
    ) -> Result<Response<AddAllowedDomainResponse>, Status> {
        self.features.add_allowed_domain.grpc(request).await
    }

    async fn list_allowed_domains(
        &self,
        request: Request<ListAllowedDomainsRequest>,
    ) -> Result<Response<ListAllowedDomainsResponse>, Status> {
        self.features.list_allowed_domains.grpc(request).await
    }

    async fn remove_allowed_domain(
        &self,
        request: Request<RemoveAllowedDomainRequest>,
    ) -> Result<Response<RemoveAllowedDomainResponse>, Status> {
        self.features.remove_allowed_domain.grpc(request).await
    }

    async fn verify_allowed_domain(
        &self,
        request: Request<VerifyAllowedDomainRequest>,
    ) -> Result<Response<VerifyAllowedDomainResponse>, Status> {
        self.features.verify_allowed_domain.grpc(request).await
    }

    async fn list_join_offers(
        &self,
        request: Request<ListJoinOffersRequest>,
    ) -> Result<Response<ListJoinOffersResponse>, Status> {
        self.features.list_join_offers.grpc(request).await
    }

    async fn accept_join_offer(
        &self,
        request: Request<AcceptJoinOfferRequest>,
    ) -> Result<Response<AcceptJoinOfferResponse>, Status> {
        self.features.accept_join_offer.grpc(request).await
    }
}
