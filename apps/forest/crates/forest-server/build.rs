use std::{env, fs, path::Path};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new("../../interface/proto");
    let dir = root.join("forest/v1");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut protos = fs::read_dir(dir)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()?;
    protos.retain(|p| p.extension().is_some_and(|ext| ext == "proto"));
    protos.sort_unstable();

    let descriptors = protox::compile(protos, [root])?;
    let mut services = String::new();
    for file in descriptors.file {
        let package = file.package();
        for service in &file.service {
            let name = format!("{package}.{}", service.name());
            services.push_str(&format!("{name:?} => &[\n"));
            for method in &service.method {
                let method_name = format!("{name}/{}", method.name());
                let shape = if method.client_streaming() || method.server_streaming() {
                    "streaming"
                } else {
                    "unary"
                };
                services.push_str(&format!("({method_name:?}, {shape:?}),\n"));
            }
            services.push_str("],\n");
        }
    }
    assert!(!services.is_empty(), "no RPC service descriptors found");
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("rpc_methods.rs"),
        format!("match service {{\n{services}_ => &[],\n}}"),
    )?;
    Ok(())
}
