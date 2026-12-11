use std::{env, fs, path::Path};

fn main() -> std::io::Result<()> {
    // Tonic routes on a service prefix; its Tower layer doesn't get the matched method.
    let routes = "../forest-grpc-interface/src/grpc/forest/v1/forest.v1.tonic.rs";
    println!("cargo:rerun-if-changed={routes}");
    let source = fs::read_to_string(routes)?;
    let mut arms = String::new();
    let mut path = None;
    for line in source.lines().map(str::trim) {
        if let Some(method) = line
            .strip_prefix("\"/")
            .and_then(|line| line.strip_suffix("\" => {"))
        {
            assert!(
                path.replace(method).is_none(),
                "missing RPC shape for {path:?}"
            );
        }
        if let Some(shape) = line.strip_prefix("let res = grpc.")
            && let Some(method) = path.take()
        {
            let shape = match shape.split('(').next() {
                Some("unary") => "unary",
                Some("client_streaming" | "server_streaming" | "streaming") => "streaming",
                _ => panic!("unknown RPC shape for {method}: {shape}"),
            };
            arms.push_str(&format!("\"/{method}\" => ({method:?}, {shape:?}),\n"));
        }
    }
    assert!(
        !arms.is_empty() && path.is_none(),
        "no complete tonic method registry"
    );
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("rpc_methods.rs"),
        format!("match path {{\n{arms}_ => (\"_OTHER\", \"unknown\"),\n}}"),
    )
}
