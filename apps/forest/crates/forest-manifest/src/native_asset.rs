//! Native deployment files are text on the existing artifact RPC and in blob storage.
//! Terraform source assets and native ZIPs may use an opaque wire encoding.
use std::borrow::Cow;

// Keep a small opaque input well below the transport limit, including hex expansion.
pub const MAX_ZIP_BYTES: usize = 64 * 1024;
const PREFIX: &str = "forest-native-zip-v1:";
const BINARY_PREFIX: &str = "forest-source-binary-v1:";
pub const MAX_BINARY_BYTES: usize = 256 * 1024;
pub const SOURCE_CODEC_KEY: &str = "forest_source_asset_codec";
pub const SOURCE_CODEC_V1: &str = "opaque-v1";

pub fn allowed_path(path: &str) -> bool {
    if path == "forest.cue" || path.ends_with("forest/config.json") {
        return false;
    }
    let mut parts = path.rsplit('/');
    let file = parts.next().unwrap();
    (file == ".terraform.lock.hcl" || safe_part(file)) && parts.all(safe_part)
}

fn safe_part(part: &str) -> bool {
    if part.is_empty()
        || part.starts_with('.')
        || part.ends_with(['.', ' ', '~'])
        || part.contains(['\\', ':'])
        || part.chars().any(char::is_control)
    {
        return false;
    }
    let name = part.to_ascii_lowercase();
    !reserved(&name) && !name.split('.').skip(1).any(private_extension)
}

fn private_extension(ext: &str) -> bool {
    matches!(
        ext,
        "tfvars"
            | "tfstate"
            | "tfplan"
            | "plan"
            | "backup"
            | "pem"
            | "p12"
            | "key"
            | "pfx"
            | "kubeconfig"
            | "tfrc"
            | "env"
    )
}

fn reserved(name: &str) -> bool {
    matches!(
        name,
        "restore"
            | "secure"
            | "node_modules"
            | "target"
            | "vendor"
            | "credentials"
            | "plan"
            | "terraform.rc"
            | "tofu.rc"
    ) || ["restore_imports", "crash.", "crash-", "credentials."]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

pub fn zip_path(name: &str) -> bool {
    name.ends_with(".zip") && !name.contains(['*', '?', '[', ']', '{', '}']) && allowed_path(name)
}

/// The deployment RPC carries paths relative to `.forest/deployment`, not to the root.
pub fn deployment_source(path: &str) -> Option<&str> {
    path.split_once("/forest/terraform@1/")
        .map(|(_, name)| name)
}

pub fn deployment_zip(path: &str) -> Option<&str> {
    let (env, rest) = path.split_once('/')?;
    let (selector, name) = rest.split_once("/forest/terraform@1/")?;
    let destination = selector.strip_prefix('^')?.strip_suffix('$')?;
    let slug = |s: &str| {
        s.starts_with(|c: char| c.is_ascii_lowercase())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    (slug(env) && slug(destination) && zip_path(name)).then_some(name)
}

pub fn encode_zip(name: &str, bytes: &[u8]) -> Result<String, &'static str> {
    if !zip_path(name) || !(1..=MAX_ZIP_BYTES).contains(&bytes.len()) {
        return Err("expected an exact nonempty ZIP asset of at most 64 KiB");
    }
    let mut wire = vec![0; PREFIX.len() + 2 * bytes.len()];
    wire[..PREFIX.len()].copy_from_slice(PREFIX.as_bytes());
    hex::encode_to_slice(bytes, &mut wire[PREFIX.len()..]).expect("exact hex buffer");
    Ok(String::from_utf8(wire).expect("ASCII envelope"))
}

/// Whether a `.zip` input uses the opaque native envelope instead of plain text.
pub fn is_encoded_zip(wire: &str) -> bool {
    wire.starts_with(PREFIX)
}

pub fn is_encoded_binary(wire: &str) -> bool {
    wire.starts_with(BINARY_PREFIX)
}

pub fn encode_source(name: &str, data: Vec<u8>) -> Result<String, &'static str> {
    if name.ends_with(".zip") {
        return encode_zip(name, &data);
    }
    let binary = match String::from_utf8(data) {
        Ok(text) if !text.contains('\0') && !is_encoded_zip(&text) && !is_encoded_binary(&text) => {
            return Ok(text);
        }
        Ok(text) => text.into_bytes(),
        Err(invalid) => invalid.into_bytes(),
    };
    if !allowed_path(name) || binary.len() > MAX_BINARY_BYTES {
        return Err("invalid binary source asset");
    }
    let mut wire = vec![0; BINARY_PREFIX.len() + 2 * binary.len()];
    wire[..BINARY_PREFIX.len()].copy_from_slice(BINARY_PREFIX.as_bytes());
    hex::encode_to_slice(binary, &mut wire[BINARY_PREFIX.len()..]).expect("exact hex buffer");
    Ok(String::from_utf8(wire).expect("ASCII envelope"))
}

/// Decode when the annotation declares the source codec version.
pub fn source_bytes<'a>(name: &str, wire: &'a str) -> Result<Cow<'a, [u8]>, &'static str> {
    if let Some(body) = wire.strip_prefix(BINARY_PREFIX) {
        if !allowed_path(name)
            || name.ends_with(".zip")
            || !(2..=2 * MAX_BINARY_BYTES).contains(&body.len())
            || body.bytes().any(|b| b.is_ascii_uppercase())
        {
            return Err("noncanonical binary source encoding");
        }
        return hex::decode(body)
            .map(Cow::Owned)
            .map_err(|_| "noncanonical binary source encoding");
    }
    bytes(name, wire)
}

pub fn bytes<'a>(name: &str, wire: &'a str) -> Result<Cow<'a, [u8]>, &'static str> {
    if !name.ends_with(".zip") {
        if wire.starts_with(PREFIX) || wire.contains('\0') {
            return Err("unexpected binary deployment file");
        }
        return Ok(Cow::Borrowed(wire.as_bytes()));
    }
    let body = wire.strip_prefix(PREFIX).ok_or("missing ZIP encoding")?;
    if !zip_path(name)
        || !(2..=2 * MAX_ZIP_BYTES).contains(&body.len())
        || body.bytes().any(|b| b.is_ascii_uppercase())
    {
        return Err("invalid ZIP asset");
    }
    hex::decode(body)
        .map(Cow::Owned)
        .map_err(|_| "noncanonical ZIP encoding")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_transport_round_trips_opaque_bytes_and_refuses_unsafe_names() {
        let name = "images/example.png";
        let data = [0x89, 0, 0xff];
        let wire = encode_source(name, data.into()).unwrap();
        assert_eq!(source_bytes(name, &wire).unwrap().as_ref(), data);
        assert!(source_bytes("credentials/example.png", &wire).is_err());
        assert!(source_bytes(name, &format!("{wire}F0")).is_err());
        for text in ["forest-source-binary-v1:4142", "forest-native-zip-v1:4142"] {
            let encoded = encode_source("asset.txt", text.as_bytes().into()).unwrap();
            assert_eq!(
                source_bytes("asset.txt", &encoded).unwrap().as_ref(),
                text.as_bytes()
            );
        }
        assert_eq!(
            bytes("asset.txt", "forest-source-binary-v1:4142")
                .unwrap()
                .as_ref(),
            b"forest-source-binary-v1:4142"
        );
        assert!(encode_source(name, vec![0; MAX_BINARY_BYTES + 1]).is_err());
        let ordinary = "λ content\n";
        let text = encode_source("role.json", ordinary.as_bytes().into()).unwrap();
        assert_eq!(text, ordinary);
    }

    #[test]
    fn zip_transport_is_canonical_bounded_and_never_accepted_as_text() {
        let path = "layers/collector.zip";
        let content = vec![0xff; MAX_ZIP_BYTES];
        let wire = encode_zip(path, &content).unwrap();
        assert_eq!(bytes(path, &wire).unwrap().as_ref(), content);
        assert!(bytes("layers/collector.tf", &wire).is_err());
        assert!(bytes(path, &(wire + "00")).is_err());
        for body in ["", "0", "zz", "Aa", "00\n", "00 "] {
            assert!(bytes(path, &format!("{PREFIX}{body}")).is_err());
        }
        assert!(bytes(path, "raw text").is_err());
        assert!(encode_zip(path, &[]).is_err());
        assert!(encode_zip(path, &vec![0; MAX_ZIP_BYTES + 1]).is_err());
        for unsafe_path in ["secure/x.zip", "../x.zip", "*.zip", "a.tfvars.zip", "x.ZIP"] {
            assert!(bytes(unsafe_path, &format!("{PREFIX}00")).is_err());
        }
    }
}
