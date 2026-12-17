use sha2::{Digest, Sha256};

use super::object_store::ObjectStore;

const MODULE_CUE_PATH: &str = "cue.mod/module.cue";

pub async fn publish_cue_module(
    store: &ObjectStore,
    organisation: &str,
    name: &str,
    version: &str,
    cue_files: &[(String, Vec<u8>)],
) -> anyhow::Result<()> {
    if cue_files.is_empty() {
        return Ok(());
    }

    let module_cue_content = format!(
        "module: \"forest.sh/{organisation}/{name}@v0\"\nlanguage: {{\n\tversion: \"v0.16.1\"\n}}\nsource: {{\n\tkind: \"self\"\n}}\n"
    );
    let zip_data = build_zip(&module_cue_content, cue_files)?;

    let layer_digest = format!("sha256:{}", hex::encode(Sha256::digest(&zip_data)));
    let layer_size = zip_data.len();
    store
        .put(&format!("oci/blobs/{layer_digest}"), &zip_data)
        .await?;

    let config_data = b"{}";
    let config_digest = format!("sha256:{}", hex::encode(Sha256::digest(config_data)));
    let config_size = config_data.len();
    store
        .put(&format!("oci/blobs/{config_digest}"), config_data)
        .await?;

    let module_cue_bytes = module_cue_content.as_bytes();
    let module_cue_digest = format!("sha256:{}", hex::encode(Sha256::digest(module_cue_bytes)));
    let module_cue_size = module_cue_bytes.len();
    store
        .put(&format!("oci/blobs/{module_cue_digest}"), module_cue_bytes)
        .await?;

    let manifest = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {
            "mediaType": "application/vnd.cue.module.v1+json",
            "digest": config_digest,
            "size": config_size,
        },
        "layers": [
            {
                "mediaType": "application/zip",
                "digest": layer_digest,
                "size": layer_size,
            },
            {
                "mediaType": "application/vnd.cue.modulefile.v1",
                "digest": module_cue_digest,
                "size": module_cue_size,
            }
        ]
    });

    let manifest_bytes = serde_json::to_vec(&manifest)?;
    let manifest_digest = format!("sha256:{}", hex::encode(Sha256::digest(&manifest_bytes)));

    let registry_domain =
        std::env::var("FOREST_CUE_DOMAIN").unwrap_or_else(|_| "forest.sh".to_string());
    let module_path = format!("{registry_domain}/{organisation}/{name}");

    store
        .put(
            &format!("oci/{module_path}/manifests/v{version}"),
            &manifest_bytes,
        )
        .await?;

    store
        .put(
            &format!("oci/{module_path}/manifests/{manifest_digest}"),
            &manifest_bytes,
        )
        .await?;

    tracing::info!(
        target: "forest_server::oci_registry",
        "published OCI CUE module {module_path}:v{version} ({} files, {} bytes)",
        cue_files.len(),
        layer_size,
    );

    Ok(())
}

fn build_zip(module_cue: &str, cue_files: &[(String, Vec<u8>)]) -> anyhow::Result<Vec<u8>> {
    use std::io::Write;

    let module_cue_in_zip = cue_files
        .iter()
        .find(|(path, _)| path == MODULE_CUE_PATH)
        .map_or(module_cue.as_bytes(), |(_, content)| content.as_slice());

    let mut zip_data = Vec::new();
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_data));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file(MODULE_CUE_PATH, options)?;
    zip.write_all(module_cue_in_zip)?;
    for (file_name, content) in cue_files {
        if file_name != MODULE_CUE_PATH {
            zip.start_file(file_name, options)?;
            zip.write_all(content)?;
        }
    }
    zip.finish()?;
    Ok(zip_data)
}

#[cfg(test)]
mod publish_cue_module_tests {
    use super::*;
    use std::io::Read;

    fn entries(zip_data: &[u8]) -> Vec<String> {
        let mut archive =
            zip::ZipArchive::new(std::io::Cursor::new(zip_data)).expect("readable zip");
        (0..archive.len())
            .map(|i| archive.by_index(i).expect("entry").name().to_string())
            .collect()
    }

    fn read_entry(zip_data: &[u8], name: &str) -> String {
        let mut archive =
            zip::ZipArchive::new(std::io::Cursor::new(zip_data)).expect("readable zip");
        let mut f = archive.by_name(name).expect("entry present");
        let mut s = String::new();
        f.read_to_string(&mut s).expect("utf8");
        s
    }

    #[test]
    fn a_component_shipping_its_own_module_file_still_packages() {
        let files = vec![
            (
                MODULE_CUE_PATH.to_string(),
                b"module: \"forest.sh/forest/sdk@v0\"\n".to_vec(),
            ),
            ("spec.cue".to_string(), b"package sdk\n".to_vec()),
        ];

        let zip_data =
            build_zip("module: \"forest.sh/forest/sdk@v0\"\n", &files).expect("packages");
        let names = entries(&zip_data);

        assert_eq!(
            names.iter().filter(|n| *n == MODULE_CUE_PATH).count(),
            1,
            "the module file must appear exactly once; got {names:?}"
        );
        assert!(names.contains(&"spec.cue".to_string()));
    }

    #[test]
    fn the_components_own_module_file_wins() {
        let authored = "module: \"forest.sh/forest/deployment@v0\"\ndeps: {\n\t\"forest.sh/forest/sdk@v0\": {\n\t\tv: \"v0.7.0\"\n\t}\n}\n";
        let files = vec![
            (MODULE_CUE_PATH.to_string(), authored.as_bytes().to_vec()),
            ("forest.cue".to_string(), b"package deployment\n".to_vec()),
        ];

        let zip_data =
            build_zip("module: \"forest.sh/forest/deployment@v0\"\n", &files).expect("packages");

        assert_eq!(
            read_entry(&zip_data, MODULE_CUE_PATH),
            authored,
            "the uploaded module file carries the component's deps; a synthesised \
             one would silently drop them"
        );
    }

    #[test]
    fn a_component_without_a_module_file_still_gets_one() {
        let files = vec![("spec.cue".to_string(), b"package sdk\n".to_vec())];

        let zip_data =
            build_zip("module: \"forest.sh/forest/sdk@v0\"\n", &files).expect("packages");

        assert!(
            read_entry(&zip_data, MODULE_CUE_PATH).contains("forest.sh/forest/sdk@v0"),
            "a synthesised module file should name the module"
        );
    }
}
