use forest_features::{
    commands::{
        accept_join_offer::AcceptJoinOffer, add_allowed_domain::AddAllowedDomain,
        add_member::AddMember, create_organisation::CreateOrganisation,
        remove_allowed_domain::RemoveAllowedDomain, remove_member::RemoveMember,
        set_organisation_visibility::SetOrganisationVisibility,
        update_member_role::UpdateMemberRole, verify_allowed_domain::VerifyAllowedDomain,
    },
    queries::{
        get_organisation::GetOrganisation, get_visibility::GetVisibility,
        list_allowed_domains::ListAllowedDomains, list_join_offers::ListJoinOffers,
        list_members::ListMembers, list_my_organisations::ListMyOrganisations,
        search_organisations::SearchOrganisations,
    },
};
use forest_infrastructure::{ports::dns::Dns, runtime::authorize::Authorizer};
use forest_persistence::repositories::organisation_directory::{
    OrganisationDirectory, PgOrganisationDirectory,
};

use super::State;
use crate::grpc::authorize::ServerAuthorizer;

pub struct OrganisationFeatures {
    pub create_organisation: CreateOrganisation,
    pub get_organisation: GetOrganisation,
    pub search_organisations: SearchOrganisations,
    pub list_my_organisations: ListMyOrganisations,
    pub add_member: AddMember,
    pub remove_member: RemoveMember,
    pub update_member_role: UpdateMemberRole,
    pub set_organisation_visibility: SetOrganisationVisibility,
    pub get_visibility: GetVisibility,
    pub list_members: ListMembers,
    pub add_allowed_domain: AddAllowedDomain,
    pub list_allowed_domains: ListAllowedDomains,
    pub remove_allowed_domain: RemoveAllowedDomain,
    pub verify_allowed_domain: VerifyAllowedDomain,
    pub list_join_offers: ListJoinOffers,
    pub accept_join_offer: AcceptJoinOffer,
}

pub trait OrganisationDirectoryState {
    fn organisation_directory(&self) -> OrganisationDirectory;
    fn organisation_features(&self) -> OrganisationFeatures;
}

impl OrganisationDirectoryState for State {
    fn organisation_directory(&self) -> OrganisationDirectory {
        OrganisationDirectory::new(PgOrganisationDirectory::new(self.db.clone()))
    }

    fn organisation_features(&self) -> OrganisationFeatures {
        let directory = self.organisation_directory();
        let authorizer = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        let claims = authorizer.user_claims();
        OrganisationFeatures {
            create_organisation: CreateOrganisation::new(directory.clone(), claims.clone()),
            get_organisation: GetOrganisation::new(directory.clone()),
            search_organisations: SearchOrganisations::new(directory.clone()),
            list_my_organisations: ListMyOrganisations::new(directory.clone(), claims.clone()),
            add_member: AddMember::new(directory.clone(), claims.clone()),
            remove_member: RemoveMember::new(directory.clone(), claims.clone()),
            update_member_role: UpdateMemberRole::new(directory.clone(), claims.clone()),
            set_organisation_visibility: SetOrganisationVisibility::new(
                directory.clone(),
                authorizer.clone(),
            ),
            get_visibility: GetVisibility::new(directory.clone(), authorizer.clone()),
            list_members: ListMembers::new(directory.clone(), authorizer.clone()),
            add_allowed_domain: AddAllowedDomain::new(directory.clone(), authorizer.clone()),
            list_allowed_domains: ListAllowedDomains::new(directory.clone(), authorizer.clone()),
            remove_allowed_domain: RemoveAllowedDomain::new(directory.clone(), authorizer.clone()),
            verify_allowed_domain: VerifyAllowedDomain::new(
                directory.clone(),
                authorizer.clone(),
                Dns::new(self.dns_resolver.clone()),
            ),
            list_join_offers: ListJoinOffers::new(directory.clone(), claims.clone()),
            accept_join_offer: AcceptJoinOffer::new(directory.clone(), claims.clone()),
        }
    }
}
