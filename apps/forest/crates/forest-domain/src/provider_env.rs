const MAX_NAME_BYTES: usize = 128;

const RESERVED: &[&str] = &[
    "_",
    "ALL_PROXY",
    "BASH_ENV",
    "CHECKPOINT_DISABLE",
    "CI",
    "ENV",
    "GCONV_PATH",
    "GOCOVERDIR",
    "GODEBUG",
    "GOGC",
    "GOMAXPROCS",
    "GOMEMLIMIT",
    "GOTRACEBACK",
    "HOME",
    "HOSTALIASES",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "IFS",
    "LANG",
    "LANGUAGE",
    "LOCALDOMAIN",
    "LOGNAME",
    "NETRC",
    "NO_COLOR",
    "NO_PROXY",
    "OLDPWD",
    "PATH",
    "PWD",
    "RES_OPTIONS",
    "SHELL",
    "SSH_ASKPASS",
    "SSH_AUTH_SOCK",
    "TEMP",
    "TMP",
    "TMPDIR",
    "TZ",
    "TZDIR",
    "USER",
];

const RESERVED_PREFIXES: &[&str] = &[
    "AWS_",
    "DYLD_",
    "FOREST_",
    "GITHUB_",
    "GIT_",
    "LC_",
    "LD_",
    "SSL_CERT_",
    "TF_",
    "TOFU_",
    "XDG_",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error(
        "is not an environment name; use upper-case letters, digits and '_', not starting with a digit"
    )]
    Invalid,
    #[error("is reserved for Forest and cannot be set as provider environment")]
    Reserved,
}

/// Every name Forest itself sets on the runner must answer `true`, or provider environment could
/// replace it.
pub fn reserved(name: &str) -> bool {
    RESERVED.contains(&name)
        || (!name.starts_with("GITHUB_APP_")
            && RESERVED_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix)))
}

pub fn validate_name(name: &str) -> Result<(), Refused> {
    let mut bytes = name.bytes();
    let well_formed = name.len() <= MAX_NAME_BYTES
        && bytes
            .next()
            .is_some_and(|first| first.is_ascii_uppercase() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
    if !well_formed {
        return Err(Refused::Invalid);
    }
    if reserved(name) {
        return Err(Refused::Reserved);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vendor_forest_has_never_heard_of_is_accepted() {
        for name in [
            "HUBSPOT_ACCESS_TOKEN",
            "DATADOG_API_KEY",
            "GOOGLE_CREDENTIALS",
            "PAGERDUTY_TOKEN",
            "ALGOLIA_APP_ID",
            "_PRIVATE",
            "S3_ENDPOINT",
            "LDAP_BIND_PASSWORD",
            "TFE_TOKEN",
            "GITHUB_APP_ID",
            "GITHUB_APP_INSTALLATION_ID",
            "GITHUB_APP_PEM_FILE",
        ] {
            assert_eq!(validate_name(name), Ok(()), "{name}");
        }
    }

    #[test]
    fn a_name_that_is_not_an_upper_case_identifier_is_refused() {
        let long = "A".repeat(MAX_NAME_BYTES + 1);
        for name in [
            "",
            "hubspot_access_token",
            "Datadog_Api_Key",
            "1PASSWORD_TOKEN",
            "API-KEY",
            "API KEY",
            "API_KEY=value",
            "API_KEY\0",
            "ÆBLE_TOKEN",
            long.as_str(),
        ] {
            assert_eq!(validate_name(name), Err(Refused::Invalid), "{name}");
        }
    }

    #[test]
    fn a_name_forest_or_the_phase_credentials_own_is_refused() {
        for name in [
            "PATH",
            "HOME",
            "SHELL",
            "_",
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "DYLD_INSERT_LIBRARIES",
            "TF_VAR_FOREST_ROLE_ARNS",
            "TF_CLI_ARGS_PLAN",
            "TF_HTTP_PASSWORD",
            "TF_CLI_CONFIG_FILE",
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_PROFILE",
            "FOREST_TERRAFORM_PROVIDER_MIRROR_URL",
            "GITHUB_TOKEN",
            "GITHUB_OWNER",
            "GITHUB_BASE_URL",
            "GIT_SSH_COMMAND",
            "XDG_CONFIG_HOME",
            "SSL_CERT_FILE",
            "HTTPS_PROXY",
            "TMPDIR",
            "CI",
            "GODEBUG",
            "NETRC",
        ] {
            assert_eq!(validate_name(name), Err(Refused::Reserved), "{name}");
        }
    }
}
