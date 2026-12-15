use std::{env, fs, path::Path};

use prost::Message;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new("../../interface/proto");
    let lookup = root.join("forest/v1/release_intents.proto");
    let settings = root.join("forest/v1/projection_settings.proto");
    let observations = root.join("forest/v1/github_pr_observations.proto");
    let releases = root.join("forest/v1/releases.proto");
    for proto in [&lookup, &settings, &observations, &releases] {
        println!("cargo:rerun-if-changed={}", proto.display());
    }
    let mut descriptors = protox::compile([lookup, settings, observations], [root])?;
    for file in &mut descriptors.file {
        if file.name() == "forest/v1/releases.proto" {
            file.service.clear();
        }
    }
    let descriptor = Path::new(&env::var_os("OUT_DIR").unwrap()).join("release_intents.bin");
    fs::write(&descriptor, descriptors.encode_to_vec())?;
    connectrpc_build::Config::new()
        .files(&[
            "forest/v1/release_intents.proto",
            "forest/v1/projection_settings.proto",
            "forest/v1/github_pr_observations.proto",
            "forest/v1/releases.proto",
        ])
        .descriptor_set(descriptor)
        .emit_rerun_directives(false)
        .generate_json(true)
        .gate_client_feature(true)
        .include_file("_connectrpc.rs")
        .compile()?;
    Ok(())
}
