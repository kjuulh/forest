use std::collections::HashSet;

pub const ADMINS: &str = "admins";

pub const MAX_APPROVERS: usize = 32;

pub fn validate(owner: &str, approvers: &[String]) -> anyhow::Result<()> {
    if approvers.len() > MAX_APPROVERS {
        anyhow::bail!(
            "{owner} names {} approvers; the limit is {MAX_APPROVERS}",
            approvers.len()
        );
    }
    let mut seen = HashSet::new();
    for name in approvers {
        if name.trim().is_empty() || name.trim() != name {
            anyhow::bail!(
                "{owner} names approver '{name}'; an approver is a username or '{ADMINS}'"
            );
        }
        if !seen.insert(name.as_str()) {
            anyhow::bail!("{owner} names approver '{name}' twice");
        }
    }
    Ok(())
}
