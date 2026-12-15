use std::{
    cell::Cell,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use aws_sdk_kms::config::{
    BehaviorVersion, Credentials, Region, StalledStreamProtectionConfig,
    http::{HttpRequest, HttpResponse},
};
use aws_smithy_runtime_api::client::{
    http::{
        HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpConnector,
    },
    result::ConnectorError,
};
use http_body_util::{BodyExt, Full};
use tracing::Level;

use super::*;
use crate::{Purpose, ScopeId};

const DEK: &[u8; 32] = b"QQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQ";
const ENCODED_DEK: &str = "UVFRUVFRUVFRUVFRUVFRUVFRUVFRUVFRUVFRUVFRUVE=";
const ARN: &str = "arn:aws:kms:eu-west-1:000000000000:key/mrk-00000000000000000000000000000001";

thread_local! {
    pub(super) static LIVE_SECRETS: Cell<isize> = const { Cell::new(0) };
}

fn live_secrets() -> isize {
    LIVE_SECRETS.with(Cell::get)
}

struct TraceBytes(Arc<Mutex<Vec<u8>>>);

impl io::Write for TraceBytes {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn trace_capture() -> (Arc<Mutex<Vec<u8>>>, impl tracing::Subscriber + Send + Sync) {
    let traces = Arc::new(Mutex::new(Vec::new()));
    let writer = Arc::clone(&traces);
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(Level::TRACE)
        .with_writer(move || TraceBytes(Arc::clone(&writer)))
        .finish();
    (traces, subscriber)
}

fn client(http: impl HttpClient + 'static) -> Client {
    Client::from_conf(
        Builder::new()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("eu-west-1"))
            .credentials_provider(Credentials::new(
                "test-access",
                "test-secret",
                None,
                None,
                "test",
            ))
            .stalled_stream_protection(StalledStreamProtectionConfig::disabled())
            .http_client(http)
            .build(),
    )
}

#[derive(Clone)]
struct Replay {
    status: u16,
    json: String,
    sent: Arc<Mutex<Option<HttpRequest>>>,
}

impl fmt::Debug for Replay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Replay")
    }
}

impl HttpConnector for Replay {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        *self.sent.lock().unwrap() = Some(request);
        let body = SdkBody::from_body_1_x(Full::new(Bytes::from(self.json.clone())));
        let mut reply = HttpResponse::new(self.status.try_into().unwrap(), body);
        reply
            .headers_mut()
            .insert("content-type", "application/x-amz-json-1.1");
        HttpConnectorFuture::ready(Ok(reply))
    }
}

impl HttpClient for Replay {
    fn http_connector(
        &self,
        _: &HttpConnectorSettings,
        _: &RuntimeComponents,
    ) -> SharedHttpConnector {
        SharedHttpConnector::new(self.clone())
    }
}

fn replay(status: u16, json: String) -> (Client, Arc<Mutex<Option<HttpRequest>>>) {
    let sent = Arc::default();
    let replay = Replay {
        status,
        json,
        sent: Arc::clone(&sent),
    };
    (client(replay), sent)
}

fn kms(status: u16, json: String) -> AwsKms {
    AwsKms::new(replay(status, json).0)
}

fn encrypted() -> String {
    format!(r#"{{"KeyId":"{ARN}","CiphertextBlob":"AA=="}}"#)
}

fn decrypted() -> String {
    format!(r#"{{"KeyId":"{ARN}","Plaintext":"{ENCODED_DEK}"}}"#)
}

fn rejected() -> String {
    format!(
        r#"{{"__type":"InvalidCiphertextException","message":"{} {ENCODED_DEK}"}}"#,
        std::str::from_utf8(DEK).unwrap()
    )
}

fn scope() -> ScopeId {
    ScopeId::from_uuids(
        uuid::Uuid::nil(),
        uuid::Uuid::nil(),
        uuid::Uuid::nil(),
        uuid::Uuid::nil(),
    )
}

fn contains(buffer: &[u8], needle: &[u8]) -> bool {
    buffer.windows(needle.len()).any(|part| part == needle)
}

fn assert_no_key(traces: &[u8]) {
    assert!(!contains(traces, DEK), "trace output holds the raw key");
    assert!(
        !contains(traces, ENCODED_DEK.as_bytes()),
        "trace output holds the encoded key"
    );
}

#[tokio::test]
async fn key_bearing_bodies_format_without_their_bytes() {
    let key = || Bytes::from_static(ENCODED_DEK.as_bytes());
    let control = format!("{:?}", SdkBody::from(key()));
    assert!(contains(control.as_bytes(), ENCODED_DEK.as_bytes()));

    let request = format!("{:?}", SdkBody::from_body_1_x(OpaqueBody(Some(key()))));
    let mut response = SdkBody::from_body_1_x(Collect {
        inner: SdkBody::from(key()),
        buffer: None,
    });
    let pending = format!("{response:?}");
    let collected = (&mut response).collect().await.unwrap().to_bytes();
    assert!(collected == key(), "collection changed the response bytes");
    assert_eq!(live_secrets(), 1);
    drop(collected);
    assert_eq!(live_secrets(), 0);
    assert_no_key(request.as_bytes());
    assert_no_key(pending.as_bytes());
}

#[tokio::test]
async fn sdk_traces_keep_message_metadata_without_key_bytes() {
    let scope = scope();
    let context = KmsContext::new(&scope, Purpose::State, b"fixture");
    let (traces, subscriber) = trace_capture();
    async {
        let encrypt = kms(200, encrypted());
        assert!(encrypt.send_encrypt(ARN, &context, DEK).await.is_ok());
        let decrypt = kms(200, decrypted());
        let out = decrypt.send_decrypt(ARN, &context, &[0]).await.unwrap();
        assert!(&*out.dek == DEK, "unexpected synthetic decrypted bytes");
    }
    .with_subscriber(subscriber)
    .await;
    let traces = traces.lock().unwrap();
    assert!(contains(&traces, b"transmitting request"));
    assert!(contains(&traces, b"received response from service"));
    assert!(contains(&traces, b"BoxBody"));
    assert_no_key(&traces);
}

#[tokio::test]
async fn adapter_hides_key_bytes_from_trace_on_success_and_error() {
    let scope = scope();
    let context = KmsContext::new(&scope, Purpose::State, b"fixture");
    let (traces, subscriber) = trace_capture();
    async {
        let encrypt = kms(200, encrypted());
        assert!(encrypt.encrypt(ARN, &context, DEK).await.is_ok());
        let decrypt = kms(200, decrypted());
        let out = decrypt.decrypt(ARN, &context, &[0]).await.unwrap();
        assert!(&*out.dek == DEK, "unexpected synthetic decrypted bytes");
        let error = kms(400, rejected());
        let error = error.decrypt(ARN, &context, &[0]).await.err().unwrap();
        tracing::error!(%error, "kms caller handled error");
        tracing::trace!("caller tracing still active");
    }
    .with_subscriber(subscriber)
    .await;
    let traces = traces.lock().unwrap();
    assert!(contains(&traces, b"caller tracing still active"));
    assert!(contains(&traces, b"kms caller handled error"));
    assert!(!contains(&traces, b"transmitting request"));
    assert_no_key(&traces);
}

#[tokio::test]
async fn encrypt_signs_and_sends_the_real_key() {
    let scope = scope();
    let context = KmsContext::new(&scope, Purpose::Plan, b"fixture");
    let (client, request) = replay(200, encrypted());
    let out = AwsKms::new(client)
        .encrypt(ARN, &context, DEK)
        .await
        .unwrap();
    assert_eq!(out.key_arn, ARN);

    let mut request = request.lock().unwrap().take().unwrap();
    let length: usize = request
        .headers()
        .get("content-length")
        .unwrap()
        .parse()
        .unwrap();
    assert!(request.headers().get("authorization").is_some());
    let body = request.take_body().collect().await.unwrap().to_bytes();
    assert_eq!(body.len(), length);
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(
        body["Plaintext"].as_str() == Some(ENCODED_DEK),
        "the transport did not receive the caller's key"
    );
    assert_eq!(body["KeyId"], ARN);
    assert_eq!(body["EncryptionContext"]["forest:purpose"], "plan");
}

#[derive(Clone, Debug, Default)]
struct Stall(Arc<AtomicBool>);

impl HttpConnector for Stall {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        self.0.store(true, Ordering::SeqCst);
        HttpConnectorFuture::new(async move {
            let _in_flight = request;
            std::future::pending::<Result<HttpResponse, ConnectorError>>().await
        })
    }
}

impl HttpClient for Stall {
    fn http_connector(
        &self,
        _: &HttpConnectorSettings,
        _: &RuntimeComponents,
    ) -> SharedHttpConnector {
        SharedHttpConnector::new(self.clone())
    }
}

#[tokio::test]
async fn key_buffers_are_released_on_success_error_and_cancellation() {
    let scope = scope();
    let context = KmsContext::new(&scope, Purpose::State, b"fixture");
    assert_eq!(live_secrets(), 0);

    assert!(
        kms(200, encrypted())
            .encrypt(ARN, &context, DEK)
            .await
            .is_ok()
    );
    assert_eq!(live_secrets(), 0);
    assert!(
        kms(400, rejected())
            .encrypt(ARN, &context, DEK)
            .await
            .is_err()
    );
    assert_eq!(live_secrets(), 0);

    let out = kms(200, decrypted()).decrypt(ARN, &context, &[0]).await;
    assert!(out.is_ok());
    assert_eq!(live_secrets(), 0);
    assert!(
        kms(400, rejected())
            .decrypt(ARN, &context, &[0])
            .await
            .is_err()
    );
    assert_eq!(live_secrets(), 0);

    let stall = Stall::default();
    let kms = AwsKms::new(client(stall.clone()));
    let mut pending = Box::pin(kms.encrypt(ARN, &context, DEK));
    for _ in 0..100 {
        if stall.0.load(Ordering::SeqCst) {
            break;
        }
        assert!(futures::poll!(pending.as_mut()).is_pending());
        tokio::task::yield_now().await;
    }
    assert!(
        stall.0.load(Ordering::SeqCst),
        "request never reached the transport"
    );
    assert_eq!(
        live_secrets(),
        1,
        "the in-flight body owns the only key copy"
    );
    drop(pending);
    assert_eq!(live_secrets(), 0);
}

struct HalfReply(Option<Bytes>);

impl Body for HalfReply {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        match self.0.take() {
            Some(chunk) => Poll::Ready(Some(Ok(Frame::data(chunk)))),
            None => Poll::Pending,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct StallMidReply(Arc<AtomicBool>);

impl HttpConnector for StallMidReply {
    fn call(&self, _: HttpRequest) -> HttpConnectorFuture {
        self.0.store(true, Ordering::SeqCst);
        let reply = decrypted();
        let half = Bytes::copy_from_slice(&reply.as_bytes()[..reply.len() - 20]);
        let body = SdkBody::from_body_1_x(HalfReply(Some(half)));
        HttpConnectorFuture::ready(Ok(HttpResponse::new(200.try_into().unwrap(), body)))
    }
}

impl HttpClient for StallMidReply {
    fn http_connector(
        &self,
        _: &HttpConnectorSettings,
        _: &RuntimeComponents,
    ) -> SharedHttpConnector {
        SharedHttpConnector::new(self.clone())
    }
}

#[tokio::test]
async fn a_decrypt_cancelled_mid_response_releases_the_partial_key() {
    let scope = scope();
    let context = KmsContext::new(&scope, Purpose::State, b"fixture");
    let stall = StallMidReply::default();
    let kms = AwsKms::new(client(stall.clone()));
    let mut pending = Box::pin(kms.decrypt(ARN, &context, &[0]));
    for _ in 0..100 {
        if live_secrets() == 1 {
            break;
        }
        assert!(futures::poll!(pending.as_mut()).is_pending());
        tokio::task::yield_now().await;
    }
    assert!(
        stall.0.load(Ordering::SeqCst),
        "request never reached the transport"
    );
    assert_eq!(
        live_secrets(),
        1,
        "the partial response holds the only key copy"
    );
    drop(pending);
    assert_eq!(live_secrets(), 0);
}
