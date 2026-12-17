use std::fs;
use std::path::{Path, PathBuf};

const EXEMPT: &[(&str, &str)] = &[
    ("users.rs::register", "anonymous account creation"),
    ("users.rs::login", "anonymous credential check"),
    (
        "users.rs::verify_login_mfa",
        "completes the login flow, no actor yet",
    ),
    (
        "users.rs::refresh_token",
        "validates the refresh token itself, no actor needed",
    ),
    (
        "users.rs::logout",
        "self-scoped via the refresh token in the request",
    ),
    ("users.rs::token_info", "introspects the caller's own token"),
    ("users.rs::get_assertion_keys", "public verification keys"),
    (
        "users.rs::get_user",
        "public lookup by id/username/email — also used by login flows",
    ),
    (
        "users.rs::update_user",
        "self-scoped — handler validates user_id matches actor",
    ),
    (
        "users.rs::delete_user",
        "self-scoped — handler validates user_id matches actor",
    ),
    (
        "users.rs::list_users",
        "admin-only via separate path-based check (see auth_layer)",
    ),
    (
        "users.rs::add_email",
        "self-scoped — user_id parsed from request matches actor",
    ),
    (
        "users.rs::remove_email",
        "self-scoped — user_id matches actor",
    ),
    (
        "users.rs::list_personal_access_tokens",
        "self-scoped — user_id matches actor",
    ),
    ("users.rs::create_personal_access_token", "self-scoped"),
    ("users.rs::delete_personal_access_token", "self-scoped"),
    ("users.rs::o_auth_login", "anonymous OAuth callback handler"),
    (
        "users.rs::link_o_auth_provider",
        "self-scoped — links to caller's user (handler must enforce)",
    ),
    (
        "users.rs::unlink_o_auth_provider",
        "self-scoped — unlinks from caller's user (handler must enforce)",
    ),
    (
        "users.rs::change_password",
        "self-scoped — current password proves identity",
    ),
    ("users.rs::setup_mfa", "self-scoped"),
    (
        "users.rs::verify_mfa",
        "completes login challenge, no actor yet",
    ),
    ("users.rs::disable_mfa", "self-scoped"),
    ("users.rs::get_user_stats", "self-scoped via the actor"),
    (
        "users.rs::verify_email",
        "service-account internal call: only proof of ownership verifies an address",
    ),
    (
        "users.rs::confirm_email_verification",
        "service-account internal call, scoped at the route",
    ),
    (
        "users.rs::initiate_device_login",
        "RFC 8628: CLI has no token yet — by design",
    ),
    (
        "users.rs::poll_device_login",
        "RFC 8628: device_code is the bearer; auth happens out-of-band in browser",
    ),
    (
        "runner.rs::get_release_files",
        "release-scoped runner token",
    ),
    ("runner.rs::get_spec_files", "release-scoped runner token"),
    (
        "runner.rs::get_release_annotation",
        "release-scoped runner token",
    ),
    ("runner.rs::get_project_info", "release-scoped runner token"),
    ("runner.rs::push_logs", "release-scoped runner token"),
    ("runner.rs::complete_release", "release-scoped runner token"),
    ("status.rs::status", "unauthenticated liveness probe"),
    (
        "destinations.rs::list_destination_types",
        "static metadata, no org context",
    ),
    (
        "release.rs::get_organisations",
        "public list of org names for UI dropdowns",
    ),
];

fn exempt_set() -> std::collections::HashSet<(&'static str, &'static str)> {
    EXEMPT
        .iter()
        .copied()
        .map(|(k, _)| (k.split("::").next().unwrap(), k.split("::").nth(1).unwrap()))
        .collect()
}

fn grpc_dir() -> PathBuf {
    // Cargo and the CI artifact runner both start the harness in this crate.
    PathBuf::from("src/grpc")
}

fn is_service_file(name: &str) -> bool {
    !matches!(
        name,
        "mod.rs" | "auth_layer.rs" | "authorize.rs" | "error.rs" | "log_layer.rs"
    )
}

#[derive(Debug)]
struct Handler {
    file: String,
    method: String,
}

fn parse_handlers(source: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = source;
    while let Some(idx) = rest.find("async fn ") {
        let after = &rest[idx + "async fn ".len()..];
        let name_end = after
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(after.len());
        let name = after[..name_end].to_string();

        let mut depth = 0usize;
        let mut i = name_end;
        let bytes = after.as_bytes();
        let mut body_start = None;
        while i < bytes.len() {
            match bytes[i] {
                b'(' => depth += 1,
                b')' => {
                    if depth > 0 {
                        depth -= 1;
                    }
                }
                b'{' if depth == 0 => {
                    body_start = Some(i);
                    break;
                }
                _ => {}
            }
            i += 1;
        }
        let Some(bs) = body_start else {
            break;
        };

        let mut brace_depth = 0i32;
        let mut j = bs;
        let mut body_end = None;
        while j < bytes.len() {
            match bytes[j] {
                b'{' => brace_depth += 1,
                b'}' => {
                    brace_depth -= 1;
                    if brace_depth == 0 {
                        body_end = Some(j);
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        let Some(be) = body_end else {
            break;
        };

        let body = &after[bs..=be];
        out.push((name, body.to_string()));
        rest = &after[be + 1..];
    }
    out
}

/// Matches `tonic::Request<` and a `Request<` imported from tonic alike: a
/// handler written against the unqualified import was skipped before, which
/// hid EventService's unauthorised handlers.
fn takes_a_grpc_request(text: &str) -> bool {
    text.contains("tonic::Request<")
        || text.contains("tonic::Streaming<")
        || text.contains(": Request<")
        || text.contains(": Streaming<")
}

/// A delegating `grpc/` impl does no work of its own: its whole body is
/// `self.features.<path>.grpc(request).await`, and the authorization and the logic live in the
/// feature entry it calls, which `every_feature_entry_authorizes_before_it_works` checks. Both
/// halves are needed, or a delegation would be a hole; a body with anything else in it does work
/// this scan cannot see, and is refused.
fn delegates_only(body: &str) -> bool {
    let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    let Some(field) = compact
        .strip_prefix("{self.features.")
        .and_then(|rest| rest.strip_suffix(".grpc(request).await}"))
    else {
        return false;
    };
    !field.is_empty()
        && field.split('.').all(|part| {
            !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

fn handler_is_authorized(body: &str) -> bool {
    body.contains("authorize::")
        || body.contains("authorize_upload")
        || body.contains("authorize_component")
        || body.contains("extract_actor_id")
        || delegates_only(body)
}

/// The other half: the entry asks for the actor before it takes the request apart, and requires a
/// role or access before it does the work.
fn feature_entry_is_authorized(body: &str) -> bool {
    // rustfmt breaks a long call between the receiver and the method, so the markers are
    // searched for on the whitespace-free text.
    let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    let (Some(actor), Some(inner), Some(require), Some(handle)) = (
        compact.find("self.auth.actor("),
        compact.find("into_inner()"),
        compact.find("self.auth.require_"),
        compact.find(".handle("),
    ) else {
        return false;
    };
    actor < inner && require < handle
}

fn features_dir() -> PathBuf {
    PathBuf::from("../forest-features/src")
}

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut walk = vec![dir.to_path_buf()];
    while let Some(dir) = walk.pop() {
        for entry in fs::read_dir(&dir).expect("read a source directory") {
            let path = entry.expect("read a directory entry").path();
            if path.is_dir() {
                walk.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// A feature that is deliberately open adds an entry to `EXEMPT_FEATURES` with its reason.
#[test]
fn every_feature_entry_authorizes_before_it_works() {
    const EXEMPT_FEATURES: &[(&str, &str)] = &[
        // Requires a caller identity, has no role or resource check, and returns an empty response.
        ("queries/get_components/grpc.rs", "grpc"),
        // public browse + optional actor for private filter
        ("queries/search_components/grpc.rs", "grpc"),
        // public component detail + optional actor
        ("queries/get_component_detail/grpc.rs", "grpc"),
        // public browse (public-only RPC, no actor required)
        ("queries/search_public_components/grpc.rs", "grpc"),
        // public detail (public-only RPC, no actor required)
        ("queries/get_public_component_detail/grpc.rs", "grpc"),
        // public manifest (public-only RPC, no actor required)
        ("queries/get_public_component_manifest/grpc.rs", "grpc"),
        // Requires a caller identity, not an organisation or resource role.
        ("commands/begin_upload_artifact/grpc.rs", "grpc"),
        // Required authentication at ingress; each message selects staging by upload ID.
        ("commands/upload_artifact/grpc.rs", "grpc"),
        // Required authentication at ingress; the upload ID selects staging to commit.
        ("commands/commit_artifact/grpc.rs", "grpc"),
        // self-scoped via AppClaims.user_id; service re-checks eligibility
        ("commands/accept_join_offer/grpc.rs", "grpc"),
        // scoped via organisation_id in request — handler must enforce
        ("commands/add_member/grpc.rs", "grpc"),
        // anyone authenticated may create their own org
        ("commands/create_organisation/grpc.rs", "grpc"),
        // scoped via organisation_id in request — handler must enforce
        ("commands/remove_member/grpc.rs", "grpc"),
        // scoped via organisation_id in request — handler must enforce
        ("commands/update_member_role/grpc.rs", "grpc"),
        // public org lookup — names are public
        ("queries/get_organisation/grpc.rs", "grpc"),
        // self-scoped via AppClaims.user_id
        ("queries/list_join_offers/grpc.rs", "grpc"),
        // scoped to caller via AppClaims.user_id
        ("queries/list_my_organisations/grpc.rs", "grpc"),
        // public org search
        ("queries/search_organisations/grpc.rs", "grpc"),
        // self-scoped
        ("queries/get_notification_preferences/grpc.rs", "grpc"),
        // self-scoped
        ("commands/set_notification_preference/grpc.rs", "grpc"),
        // self-scoped — deletes only the caller's own preference
        ("commands/reset_notification_preference/grpc.rs", "grpc"),
    ];

    let mut missing = Vec::new();
    for path in rust_files(&features_dir()) {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if name != "grpc.rs" {
            continue;
        }
        let relative = path
            .strip_prefix(features_dir())
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        let source = fs::read_to_string(&path).expect("read a feature entry");
        for (method, body) in parse_handlers(&source) {
            if EXEMPT_FEATURES.contains(&(relative.as_str(), method.as_str())) {
                continue;
            }
            if !feature_entry_is_authorized(&body) {
                missing.push(format!("{relative}::{method}"));
            }
        }
    }

    assert!(
        missing.is_empty(),
        "\nSECURITY: feature entry(ies) do not authorize before they work.\n\
         Each entry in forest-features must ask the Authorizer for the actor before it\n\
         takes the request apart (`into_inner()`) and require a role or access before it\n\
         calls the handler, or be listed in EXEMPT_FEATURES with a reason.\n\n\
         Missing:\n  - {}\n",
        missing.join("\n  - ")
    );
}

/// A ConnectRPC entry (`connect.rs`) asks for the actor and requires a role or access before it
/// touches the request in any way (a field read, a move, a borrow) and before it calls the
/// handler. Comments and string literals are blanked first, so a marker written in either does
/// not count; the scan is still textual, and the runtime interceptor stays an independent check.
fn connect_entry_is_authorized(body: &str) -> bool {
    let code = rust_tokens(body);
    let (Some(actor), Some(require), Some(handle)) = (
        code.find("self.auth.actor("),
        code.find("self.auth.require_"),
        code.find(".handle("),
    ) else {
        return false;
    };
    let touched = first_identifier(&code, "request");
    actor < require && require < handle && touched.is_none_or(|touched| require < touched)
}

/// The source with comments and string and char literals blanked, and whitespace kept only where
/// it separates two identifier characters, so rustfmt's line breaks do not split a marker.
fn rust_tokens(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::new();
    let mut pending_space = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            pending_space = true;
            continue;
        }
        if c == '/' && next == Some('*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            pending_space = true;
            continue;
        }
        let raw_hashes = (c == 'r' && !out.chars().last().is_some_and(ident))
            .then(|| {
                let hashes = chars[i + 1..].iter().take_while(|&&h| h == '#').count();
                (chars.get(i + 1 + hashes) == Some(&'"')).then_some(hashes)
            })
            .flatten();
        if let Some(hashes) = raw_hashes {
            i += hashes + 2;
            let close: String = std::iter::once('"')
                .chain(std::iter::repeat_n('#', hashes))
                .collect();
            while i < chars.len() && !chars[i..].iter().collect::<String>().starts_with(&close) {
                i += 1;
            }
            i += close.len();
            out.push_str("\"\"");
            pending_space = false;
            continue;
        }
        if c == '"' {
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                i += if chars[i] == '\\' { 2 } else { 1 };
            }
            i += 1;
            out.push_str("\"\"");
            pending_space = false;
            continue;
        }
        if c == '\'' {
            let len = if next == Some('\\') {
                chars[i + 2..]
                    .iter()
                    .position(|&q| q == '\'')
                    .map(|p| p + 3)
            } else {
                (chars.get(i + 2) == Some(&'\'')).then_some(3)
            };
            if let Some(len) = len {
                i += len;
                out.push_str("''");
                pending_space = false;
                continue;
            }
        }
        if c.is_whitespace() {
            pending_space = true;
            i += 1;
            continue;
        }
        if pending_space && ident(c) && out.chars().last().is_some_and(ident) {
            out.push(' ');
        }
        pending_space = false;
        out.push(c);
        i += 1;
    }
    out
}

/// Where `name` first appears as a whole identifier: `_request` and `request_id` do not count.
fn first_identifier(code: &str, name: &str) -> Option<usize> {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    code.match_indices(name).map(|(at, _)| at).find(|&at| {
        !code[..at].chars().last().is_some_and(ident)
            && !code[at + name.len()..].chars().next().is_some_and(ident)
    })
}

#[test]
fn every_connect_entry_authorizes_before_it_reads_the_request() {
    let mut entries = 0;
    let mut missing = Vec::new();
    for path in rust_files(&features_dir()) {
        if path.file_name().is_none_or(|name| name != "connect.rs") {
            continue;
        }
        let relative = path
            .strip_prefix(features_dir())
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        let source = fs::read_to_string(&path).expect("read a feature entry");
        for (method, body) in parse_handlers(&source) {
            entries += 1;
            if !connect_entry_is_authorized(&body) {
                missing.push(format!("{relative}::{method}"));
            }
        }
    }

    assert!(
        entries > 0,
        "no connect.rs entries found under forest-features/src"
    );
    assert!(
        missing.is_empty(),
        "\nSECURITY: ConnectRPC feature entry(ies) do not authorize before they work.\n\
         Each connect.rs entry must call `self.auth.actor(..)` and then a `self.auth.require_*`\n\
         check before it reads the request or calls the handler.\n\n\
         Missing:\n  - {}\n",
        missing.join("\n  - ")
    );
}

#[test]
fn the_connect_entry_scan_refuses_each_misordered_check() {
    let entry = "{ let actor = self.auth.actor(&ctx)?; self.auth.require_platform(&ctx, actor)?; \
                 let v = request.value; self.handle(v).await }";
    assert!(connect_entry_is_authorized(entry));
    assert!(connect_entry_is_authorized(
        "{ let actor = self\n        .auth\n        .actor(&ctx)?; self.auth.require_platform(&ctx, actor)?; \
         let request_id = ctx.header(\"x-request-id\"); let v = request.value; self.handle(v).await }"
    ));
    for mutated in [
        "{ self.auth.require_platform(&ctx, a)?; let v = request.value; self.handle(v).await }",
        "{ let a = self.auth.actor(&ctx)?; let v = request.value; self.handle(v).await }",
        "{ let a = self.auth.actor(&ctx)?; let v = request.value; \
          self.auth.require_platform(&ctx, a)?; self.handle(v).await }",
        "{ let a = self.auth.actor(&ctx)?; let r = self.handle(1).await; \
          self.auth.require_platform(&ctx, a)?; r }",
        "{ self.auth.require_platform(&ctx, x)?; let a = self.auth.actor(&ctx)?; self.handle(a).await }",
        "{ let a = self.auth.actor(&ctx)?; self.handle(request).await?; \
          self.auth.require_platform(&ctx, a) }",
        "{ let input = request; let a = self.auth.actor(&ctx)?; \
          self.auth.require_platform(&ctx, a)?; self.handle(input).await }",
        "{ let a = self.auth.actor(&ctx)?; let input = &request; \
          self.auth.require_platform(&ctx, a)?; self.handle(input).await }",
        "{ let a = self.auth.actor(&ctx)?; // self.auth.require_platform(&ctx, a)?;\n\
          let v = request.value; self.handle(v).await }",
        "{ let a = self.auth.actor(&ctx)?; let note = \"self.auth.require_platform(\"; \
          let v = request.value; self.handle(v).await }",
        "{ /* self.auth.actor(&ctx)? */ self.auth.require_platform(&ctx, a)?; \
          self.handle(1).await }",
    ] {
        assert!(!connect_entry_is_authorized(mutated), "accepted: {mutated}");
    }
}

#[test]
fn every_grpc_handler_either_authorizes_or_is_explicitly_exempt() {
    let dir = grpc_dir();
    let exempt = exempt_set();
    let mut missing: Vec<Handler> = Vec::new();

    for entry in fs::read_dir(&dir).expect("read src/grpc") {
        let entry = entry.unwrap();
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".rs") || !is_service_file(name) {
            continue;
        }

        let source = fs::read_to_string(&path).expect("read service file");

        for (method, body) in parse_handlers(&source) {
            if !takes_a_grpc_request(&body) {
                // The signature runs up to its own body. A fixed window used to be read instead,
                // which swept in the next handler's parameters: a short helper async fn sitting
                // above one was then reported as an unauthorised handler.
                let sig_pattern = format!("async fn {method}(");
                let sig_has_request = source.find(&sig_pattern).is_some_and(|i| {
                    let rest = &source[i..];
                    takes_a_grpc_request(rest.split('{').next().unwrap_or(rest))
                });
                if !sig_has_request {
                    continue;
                }
            }

            if exempt.contains(&(name, method.as_str())) {
                continue;
            }
            if !handler_is_authorized(&body) {
                missing.push(Handler {
                    file: name.to_string(),
                    method,
                });
            }
        }
    }

    if !missing.is_empty() {
        let mut msg = String::from(
            "\nSECURITY: gRPC handler(s) appear to perform no authorization.\n\
             Each handler in src/grpc/*.rs must either call authorize::*\n\
             (require_org_access / require_project_access / etc.) OR be\n\
             listed in the EXEMPT array of authz_coverage.rs with a reason.\n\n\
             Missing:\n",
        );
        for h in &missing {
            msg.push_str(&format!("  - {}::{}\n", h.file, h.method));
        }
        panic!("{msg}");
    }
}

#[test]
fn every_exempt_entry_points_at_a_real_handler() {
    let dir = grpc_dir();
    let mut dangling = Vec::new();

    let mut by_file: std::collections::HashMap<String, std::collections::HashSet<String>> =
        std::collections::HashMap::new();
    for entry in fs::read_dir(&dir).expect("read src/grpc") {
        let path = entry.unwrap().path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".rs") {
            continue;
        }
        let source = fs::read_to_string(&path).unwrap_or_default();
        let methods: std::collections::HashSet<String> = parse_handlers(&source)
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        by_file.insert(name.to_string(), methods);
    }

    for (key, _reason) in EXEMPT {
        let (file, method) = key
            .split_once("::")
            .unwrap_or_else(|| panic!("EXEMPT entry '{key}' missing '::'"));
        let exists = by_file
            .get(file)
            .map(|set| set.contains(method))
            .unwrap_or(false);
        if !exists {
            dangling.push(*key);
        }
    }

    if !dangling.is_empty() {
        panic!(
            "EXEMPT contains entries that no longer exist in src/grpc/:\n  {}\n\
             Remove them or rename so the audit list stays accurate.",
            dangling.join("\n  ")
        );
    }
}

#[test]
fn parser_finds_handlers() {
    let dir = grpc_dir();
    let mut total = 0;
    for entry in fs::read_dir(&dir).unwrap() {
        let p = entry.unwrap().path();
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".rs") {
            continue;
        }
        let src = fs::read_to_string(&p).unwrap_or_default();
        total += parse_handlers(&src).len();
    }
    assert!(
        total > 30,
        "parser found only {total} async fns across src/grpc — it likely regressed"
    );
}
