use super::*;

fn stream_of(parts: Vec<Vec<u8>>) -> forest_infrastructure::ports::object_store::ByteStream {
    Box::pin(futures::stream::iter(
        parts.into_iter().map(|p| Ok(bytes::Bytes::from(p))),
    ))
}

fn failing_stream(
    parts: Vec<Vec<u8>>,
    error: &'static str,
) -> forest_infrastructure::ports::object_store::ByteStream {
    let ok = parts
        .into_iter()
        .map(|p| Ok(bytes::Bytes::from(p)))
        .collect::<Vec<_>>();
    Box::pin(
        futures::stream::iter(ok).chain(futures::stream::once(async move {
            Err(anyhow::anyhow!(error))
        })),
    )
}

fn artifact() -> BinaryArtifact {
    BinaryArtifact {
        sha256: "ab".repeat(32),
        size_bytes: 4242,
    }
}

fn chunked(
    bytes: forest_infrastructure::ports::object_store::ByteStream,
    chunk_size: usize,
) -> impl Stream<Item = std::result::Result<DownloadBinaryResponse, Status>> {
    chunked_download(bytes, chunk_size, 0, artifact())
}

async fn collect(
    stream: impl Stream<Item = std::result::Result<DownloadBinaryResponse, Status>>,
) -> std::result::Result<Vec<Vec<u8>>, Status> {
    let mut out = Vec::new();
    let mut stream = Box::pin(stream);
    while let Some(item) = stream.next().await {
        out.push(item?.chunk);
    }
    Ok(out)
}

#[tokio::test]
async fn coalesces_small_parts_into_full_chunks_after_the_first() {
    let parts = (0..10).map(|i| vec![i as u8; 100]).collect();
    let chunks = collect(chunked(stream_of(parts), 256)).await.unwrap();
    let sizes: Vec<usize> = chunks.iter().map(|c| c.len()).collect();
    assert_eq!(sizes, vec![100, 256, 256, 256, 132]);
    assert_eq!(sizes.iter().sum::<usize>(), 1000);
}

#[tokio::test]
async fn splits_parts_larger_than_the_chunk_size() {
    let chunks = collect(chunked(stream_of(vec![vec![7u8; 1000]]), 256))
        .await
        .unwrap();
    let sizes: Vec<usize> = chunks.iter().map(|c| c.len()).collect();
    assert_eq!(sizes, vec![256, 256, 256, 232]);
}

#[tokio::test]
async fn reassembles_to_exactly_the_original_bytes() {
    let parts = vec![
        (0u8..37).collect::<Vec<u8>>(),
        (37u8..40).collect(),
        (40u8..200).collect(),
        (200u8..255).collect(),
    ];
    let expected: Vec<u8> = parts.iter().flatten().copied().collect();
    let chunks = collect(chunked(stream_of(parts), 64)).await.unwrap();
    let joined: Vec<u8> = chunks.into_iter().flatten().collect();
    assert_eq!(joined, expected, "download must be byte-identical");
}

#[tokio::test]
async fn exact_multiple_of_the_chunk_size_emits_no_empty_trailer() {
    let chunks = collect(chunked(stream_of(vec![vec![1u8; 512]]), 256))
        .await
        .unwrap();
    assert_eq!(chunks.len(), 2);
    assert!(chunks.iter().all(|c| c.len() == 256));
}

#[tokio::test]
async fn an_empty_object_yields_no_messages() {
    let chunks = collect(chunked(stream_of(vec![]), 256)).await.unwrap();
    assert!(chunks.is_empty());

    let chunks = collect(chunked(stream_of(vec![vec![], vec![], vec![]]), 256))
        .await
        .unwrap();
    assert!(chunks.is_empty());
}

#[tokio::test]
async fn a_storage_error_surfaces_as_a_stream_error() {
    let result = collect(chunked(
        failing_stream(vec![vec![1u8; 300]], "s3 connection reset"),
        256,
    ))
    .await;
    let err = result.expect_err("the storage failure must not be swallowed");
    assert_eq!(err.code(), Code::Internal);
    assert!(err.message().contains("s3 connection reset"), "{err}");
}

#[tokio::test]
async fn chunks_already_sent_before_a_failure_are_delivered() {
    let mut stream = Box::pin(chunked(
        failing_stream(vec![vec![9u8; 600]], "truncated"),
        256,
    ));
    assert_eq!(stream.next().await.unwrap().unwrap().chunk.len(), 256);
    assert_eq!(stream.next().await.unwrap().unwrap().chunk.len(), 256);
    let err = stream.next().await.unwrap().expect_err("expected failure");
    assert!(err.message().contains("truncated"));
    assert!(stream.next().await.is_none(), "stream must end after error");
}

#[tokio::test]
async fn the_production_chunk_size_is_the_legacy_wire_size() {
    assert_eq!(DOWNLOAD_CHUNK_SIZE, 1024 * 1024);
    let chunks = collect(chunked(
        stream_of(vec![vec![0u8; DOWNLOAD_CHUNK_SIZE + 7]]),
        DOWNLOAD_CHUNK_SIZE,
    ))
    .await
    .unwrap();
    assert_eq!(
        chunks.iter().map(|c| c.len()).collect::<Vec<_>>(),
        vec![DOWNLOAD_CHUNK_SIZE, 7]
    );
}

#[tokio::test]
async fn the_first_message_is_not_held_back_for_a_full_chunk() {
    let parts = futures::stream::iter(vec![Ok(bytes::Bytes::from(vec![1u8; 10]))])
        .chain(futures::stream::pending());
    let mut stream = Box::pin(chunked(Box::pin(parts), 1024 * 1024));
    let first = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
        .await
        .expect("the first message must not wait for more bytes")
        .unwrap()
        .unwrap();
    assert_eq!(first.chunk.len(), 10);
    assert_eq!(first.total_size, 4242);
}

#[tokio::test]
async fn messages_carry_their_offset_and_only_the_first_names_the_artifact() {
    let mut stream = Box::pin(chunked_download(
        stream_of(vec![vec![5u8; 300], vec![6u8; 300]]),
        256,
        8 * 1024 * 1024,
        artifact(),
    ));
    let mut messages = Vec::new();
    while let Some(m) = stream.next().await {
        messages.push(m.unwrap());
    }
    let offsets: Vec<u64> = messages.iter().map(|m| m.offset).collect();
    let base = 8 * 1024 * 1024;
    assert_eq!(offsets, vec![base, base + 256, base + 512]);
    assert_eq!(messages[0].total_size, 4242);
    assert_eq!(messages[0].sha256, "ab".repeat(32));
    assert!(
        messages[1..]
            .iter()
            .all(|m| m.total_size == 0 && m.sha256.is_empty())
    );
}
