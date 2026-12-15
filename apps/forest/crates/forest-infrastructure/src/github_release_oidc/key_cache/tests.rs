use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use super::super::tests::{JWKS, TOKEN, producer};
use super::*;

async fn serve(response: String) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/jwks", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(line, "GET /jwks HTTP/1.1\r\n");
        loop {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                break;
            }
            assert!(!line.to_ascii_lowercase().starts_with("authorization:"));
        }
        reader
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .unwrap();
    });
    (url, task)
}

#[tokio::test]
async fn an_unavailable_refresh_preserves_only_still_current_keys() {
    let cache = IssuerKeyCache::with_transport(false).unwrap();
    assert_eq!(
        cache.verify(TOKEN, &producer(), 1000),
        Err(CacheError::Stale)
    );
    let (url, fetch) = serve(format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{JWKS}",
        JWKS.len()
    ))
    .await;
    assert_eq!(cache.refresh_from(&url).await, Ok(true));
    fetch.await.unwrap();
    assert_eq!(
        cache
            .verify(TOKEN, &producer(), 1000)
            .unwrap()
            .run_id()
            .get(),
        900
    );
    assert_eq!(cache.refresh_from(&url).await, Ok(false));
    cache.state.write().unwrap().next_fetch = None;

    let (url, failed) = serve(
        "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nRetry-After: 120\r\n\r\n"
            .to_owned(),
    )
    .await;
    assert_eq!(cache.refresh_from(&url).await, Err(CacheError::Fetch));
    failed.await.unwrap();
    assert!(cache.state.read().unwrap().next_fetch.unwrap() > Instant::now() + RETRY_DELAY);
    assert!(cache.verify(TOKEN, &producer(), 1000).is_ok());
    cache.state.write().unwrap().keys.as_mut().unwrap().0 = Instant::now();
    assert_eq!(
        cache.verify(TOKEN, &producer(), 1000),
        Err(CacheError::Stale)
    );
}

#[tokio::test]
async fn a_successful_refresh_revokes_keys_the_issuer_removed() {
    let cache = IssuerKeyCache::with_transport(false).unwrap();
    let (url, fetch) = serve(format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{JWKS}",
        JWKS.len()
    ))
    .await;
    assert_eq!(cache.refresh_from(&url).await, Ok(true));
    fetch.await.unwrap();
    assert!(cache.verify(TOKEN, &producer(), 1000).is_ok());

    cache.state.write().unwrap().next_fetch = None;
    let rotated = JWKS.replace("test-only-rsa-key", "rotated-key");
    let (url, fetch) = serve(format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{rotated}",
        rotated.len()
    ))
    .await;
    assert_eq!(cache.refresh_from(&url).await, Ok(true));
    fetch.await.unwrap();
    assert_eq!(
        cache.verify(TOKEN, &producer(), 1000),
        Err(CacheError::Verify(VerifyError::UnknownKey))
    );
}

#[tokio::test]
async fn an_issuer_redirect_cannot_install_another_origin_key() {
    let cache = IssuerKeyCache::with_transport(false).unwrap();
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = other.local_addr().unwrap();
    let (url, fetch) = serve(format!(
        "HTTP/1.1 302 Found\r\nContent-Length: 0\r\nLocation: http://{address}/other\r\n\r\n"
    ))
    .await;
    let (result, contact) = tokio::join!(
        cache.refresh_from(&url),
        tokio::time::timeout(Duration::from_millis(100), other.accept())
    );
    fetch.await.unwrap();
    assert!(contact.is_err());
    assert_eq!(result, Err(CacheError::Fetch));
    assert_eq!(
        cache.verify(TOKEN, &producer(), 1000),
        Err(CacheError::Stale)
    );
}

#[tokio::test]
async fn a_chunked_key_set_above_the_cap_never_installs_keys() {
    let cache = IssuerKeyCache::with_transport(false).unwrap();
    let body = format!("{JWKS}{}", " ".repeat(MAX_RECORD));
    let (url, fetch) = serve(format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:X}\r\n{body}\r\n0\r\n\r\n",
        body.len()
    ))
    .await;
    assert_eq!(
        cache.refresh_from(&url).await,
        Err(CacheError::Verify(VerifyError::InvalidKeys))
    );
    fetch.await.unwrap();
    assert_eq!(
        cache.verify(TOKEN, &producer(), 1000),
        Err(CacheError::Stale)
    );
}
