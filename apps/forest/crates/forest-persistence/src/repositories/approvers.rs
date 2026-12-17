use std::collections::{BTreeSet, HashSet};

use anyhow::Context;
use forest_domain::{
    approvers::{ADMINS, validate},
    policies::config::PolicyConfig,
};
use sqlx::PgPool;

mod error;

pub use error::ApproverCheckError;

#[derive(Clone)]
pub struct Approvers(PgPool);

impl Approvers {
    pub fn new(db: PgPool) -> Self {
        Self(db)
    }

    pub async fn require_policy_approvers(
        &self,
        organisation: &str,
        name: &str,
        config: &PolicyConfig,
    ) -> Result<(), ApproverCheckError> {
        if let PolicyConfig::Approval(config) = config {
            self.require_known(
                organisation,
                &[(format!("policy '{name}'"), config.approvers.as_slice())],
            )
            .await?;
        }
        Ok(())
    }

    pub async fn require_known(
        &self,
        organisation: &str,
        owners: &[(String, &[String])],
    ) -> Result<(), ApproverCheckError> {
        for (owner, names) in owners {
            validate(owner, names).map_err(|err| ApproverCheckError::Invalid(err.to_string()))?;
        }
        if let Some((owner, unknown)) = first_unknown(&self.0, organisation, owners)
            .await
            .map_err(ApproverCheckError::Lookup)?
        {
            return Err(ApproverCheckError::Invalid(unknown_message(
                organisation,
                &owner,
                &unknown,
            )));
        }
        Ok(())
    }
}

/// Only for a save a person makes: materialising a preset must not re-check,
/// or a member leaving would break every project the preset reaches.
async fn first_unknown(
    db: &PgPool,
    organisation: &str,
    owners: &[(String, &[String])],
) -> anyhow::Result<Option<(String, Vec<String>)>> {
    let names: Vec<String> = owners
        .iter()
        .flat_map(|(_, approvers)| approvers.iter())
        .filter(|name| name.as_str() != ADMINS)
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if names.is_empty() {
        return Ok(None);
    }

    let members: HashSet<String> = sqlx::query_scalar!(
        r#"SELECT u.username
           FROM users u
           JOIN organisation_members m ON m.user_id = u.id
           JOIN organisations o ON o.id = m.organisation_id
           WHERE o.name = $1 AND u.username = ANY($2)"#,
        organisation,
        &names,
    )
    .fetch_all(db)
    .await
    .context("look up approvers among organisation members")?
    .into_iter()
    .collect();

    Ok(owners.iter().find_map(|(owner, approvers)| {
        let unknown: Vec<String> = approvers
            .iter()
            .filter(|name| name.as_str() != ADMINS && !members.contains(name.as_str()))
            .cloned()
            .collect();
        (!unknown.is_empty()).then(|| (owner.clone(), unknown))
    }))
}

fn unknown_message(organisation: &str, owner: &str, unknown: &[String]) -> String {
    let names = unknown
        .iter()
        .map(|n| format!("'{n}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let (noun, verb) = if unknown.len() == 1 {
        ("approver", "is not a member")
    } else {
        ("approvers", "are not members")
    };
    format!(
        "{owner} names {noun} {names}, which {verb} of organisation '{organisation}'; \
         an approver is a member's username or '{ADMINS}'"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use forest_domain::approvers::{MAX_APPROVERS, validate};

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn usernames_and_admins_are_accepted() {
        validate("stage 'plan-prod'", &names(&["kjuulh", ADMINS])).expect("valid");
        validate("stage 'plan-prod'", &[]).expect("empty is valid");
    }

    #[test]
    fn a_blank_or_padded_name_is_refused() {
        for bad in ["", "  ", " kjuulh"] {
            let err = validate("stage 'plan-prod'", &names(&[bad])).expect_err(bad);
            assert!(err.to_string().contains("username or 'admins'"), "{err}");
        }
    }

    #[test]
    fn a_name_listed_twice_is_refused() {
        let err = validate("policy 'prod'", &names(&["kjuulh", "kjuulh"])).expect_err("dup");
        assert_eq!(
            err.to_string(),
            "policy 'prod' names approver 'kjuulh' twice"
        );
    }

    #[test]
    fn more_than_the_limit_is_refused() {
        let many: Vec<String> = (0..=MAX_APPROVERS).map(|i| format!("u{i}")).collect();
        assert!(validate("stage 'x'", &many).is_err());
    }

    #[test]
    fn the_message_names_every_unknown_approver() {
        assert_eq!(
            unknown_message("acme", "stage 'plan-prod'", &names(&["ghost"])),
            "stage 'plan-prod' names approver 'ghost', which is not a member of organisation \
             'acme'; an approver is a member's username or 'admins'"
        );
        assert!(
            unknown_message("acme", "policy 'p'", &names(&["a", "b"]))
                .contains("approvers 'a', 'b', which are not members")
        );
    }
}
