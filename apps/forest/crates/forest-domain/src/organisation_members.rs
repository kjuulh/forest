pub fn validate_role(role: &str) -> anyhow::Result<()> {
    match role {
        "admin" | "member" => Ok(()),
        _ => anyhow::bail!("invalid role: {role}, must be 'admin' or 'member'"),
    }
}
