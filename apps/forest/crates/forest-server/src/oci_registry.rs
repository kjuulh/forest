use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use sha2::{Digest, Sha256};

use forest_infrastructure::ports::object_store::ObjectStore;

pub fn oci_routes(object_store: ObjectStore) -> Router {
    Router::new()
        .route("/v2/", get(version_check))
        .route(
            "/v2/{*name_and_ref}",
            get(route_dispatch).head(route_dispatch_head),
        )
        .with_state(object_store)
}

async fn version_check() -> impl IntoResponse {
    (StatusCode::OK, "")
}

async fn route_dispatch(State(store): State<ObjectStore>, Path(path): Path<String>) -> Response {
    if let Some((name, reference)) = parse_manifest_path(&path) {
        get_manifest(store, &name, &reference).await
    } else if let Some((name, digest)) = parse_blob_path(&path) {
        get_blob(store, &name, &digest).await
    } else {
        (StatusCode::NOT_FOUND, "not found").into_response()
    }
}

async fn route_dispatch_head(
    State(store): State<ObjectStore>,
    Path(path): Path<String>,
) -> Response {
    if let Some((name, reference)) = parse_manifest_path(&path) {
        head_manifest(store, &name, &reference).await
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

fn parse_manifest_path(path: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = path.rsplitn(3, '/').collect();
    if parts.len() >= 3 && parts[1] == "manifests" {
        let reference = parts[0].to_string();
        let name = parts[2].to_string();
        Some((name, reference))
    } else {
        None
    }
}

fn parse_blob_path(path: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = path.rsplitn(3, '/').collect();
    if parts.len() >= 3 && parts[1] == "blobs" {
        let digest = parts[0].to_string();
        let name = parts[2].to_string();
        Some((name, digest))
    } else {
        None
    }
}

async fn get_manifest(store: ObjectStore, name: &str, reference: &str) -> Response {
    let key = format!("oci/{name}/manifests/{reference}");

    match store.get(&key).await {
        Ok(data) => {
            let digest = format!("sha256:{}", hex::encode(Sha256::digest(&data)));
            let content_type = detect_manifest_media_type(&data);
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, content_type)
                .header("Docker-Content-Digest", &digest)
                .header(header::CONTENT_LENGTH, data.len())
                .body(Body::from(data))
                .unwrap()
        }
        Err(_) => (StatusCode::NOT_FOUND, "manifest not found").into_response(),
    }
}

async fn head_manifest(store: ObjectStore, name: &str, reference: &str) -> Response {
    let key = format!("oci/{name}/manifests/{reference}");

    match store.get(&key).await {
        Ok(data) => {
            let digest = format!("sha256:{}", hex::encode(Sha256::digest(&data)));
            let content_type = detect_manifest_media_type(&data);
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, content_type)
                .header("Docker-Content-Digest", &digest)
                .header(header::CONTENT_LENGTH, data.len())
                .body(Body::empty())
                .unwrap()
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn get_blob(store: ObjectStore, _name: &str, digest: &str) -> Response {
    let key = format!("oci/blobs/{digest}");

    match store.get(&key).await {
        Ok(data) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header("Docker-Content-Digest", digest)
            .header(header::CONTENT_LENGTH, data.len())
            .body(Body::from(data))
            .unwrap(),
        Err(_) => (StatusCode::NOT_FOUND, "blob not found").into_response(),
    }
}

fn detect_manifest_media_type(data: &[u8]) -> &'static str {
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(data) {
        if let Some(mt) = v.get("mediaType").and_then(|m| m.as_str()) {
            if mt.contains("index") {
                return "application/vnd.oci.image.index.v1+json";
            }
        }
    }
    "application/vnd.oci.image.manifest.v1+json"
}
