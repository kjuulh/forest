use std::{collections::BTreeMap, sync::Mutex};

use serde::Deserialize;
use uuid::Uuid;

use super::*;

const REPLACEMENT: &str =
    "arn:aws:kms:eu-west-1:000000000000:key/mrk-00000000000000000000000000000002";
const REPLICA: &str =
    "arn:aws:kms:eu-central-1:000000000000:key/mrk-00000000000000000000000000000001";

#[derive(Deserialize)]
struct Fixture {
    scope_uuids: [Uuid; 4],
    scope_id: String,
    kms_arn: String,
    kek_id: String,
    kek_version: String,
    kek_hex: String,
    fake_kms_key_hex: String,
    vectors: Vec<Vector>,
}

#[derive(Deserialize)]
struct Vector {
    purpose: String,
    record: Uuid,
    intent: Option<Uuid>,
    root_or_slot: Option<String>,
    payload_hex: String,
    lockfile_hex: Option<String>,
    dek_hex: String,
    body_nonce_hex: String,
    wrap_salt_hex: String,
    wrap_nonce_hex: String,
    fake_kms_blob_hex: String,
    kms_context: BTreeMap<String, String>,
    object_hex: String,
    ciphertext_bytes: u64,
    ciphertext_sha256: String,
    rejections: Vec<Rejection>,
}

#[derive(Deserialize)]
struct Rejection {
    name: String,
    scope_id: Option<String>,
    kms_arn: Option<String>,
    kek_version: Option<String>,
    kek_available: Option<bool>,
    kms_available: Option<bool>,
    object_hex: Option<String>,
    ciphertext_sha256: Option<String>,
    ciphertext_bytes: Option<u64>,
    error: RejectionError,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RejectionError {
    Binding,
    KmsKey,
    KekUnavailable,
    Kms,
    Authentication,
}

fn fixture() -> Fixture {
    serde_json::from_str(include_str!("../tests/fixtures/envelope-v2.json")).unwrap()
}

fn decode(hex: &str) -> Vec<u8> {
    hex::decode(hex).unwrap()
}

impl Fixture {
    fn scope(&self) -> ScopeId {
        let [org, env, project, binding] = self.scope_uuids;
        ScopeId::from_uuids(org, env, project, binding)
    }

    fn ring(&self) -> TestRing<'_> {
        TestRing {
            entries: vec![(
                KekRef {
                    id: &self.kek_id,
                    version: &self.kek_version,
                },
                Zeroizing::new(decode(&self.kek_hex).try_into().unwrap()),
            )],
        }
    }

    fn kms(&self) -> TestKms<'_> {
        TestKms {
            key: Some(Zeroizing::new(
                decode(&self.fake_kms_key_hex).try_into().unwrap(),
            )),
            replica: None,
            nonce: None,
            reported_arn: None,
            calls: Mutex::default(),
        }
    }

    fn policy(&self) -> KmsPolicy<'_> {
        KmsPolicy {
            current_arn: &self.kms_arn,
            historical_arns: &[],
        }
    }
}

impl Vector {
    fn binding<'a>(&'a self, scope: &'a ScopeId) -> Binding<'a> {
        let record = self.record;
        let identity = match self.purpose.as_str() {
            "state" => RecordIdentity::State { record },
            "plan" => RecordIdentity::Plan {
                record,
                intent: self.intent.unwrap(),
                root: self.root_or_slot.as_deref().unwrap(),
            },
            "plan_text" => RecordIdentity::PlanText {
                record,
                intent: self.intent.unwrap(),
                slot: self.root_or_slot.as_deref().unwrap(),
            },
            _ => panic!("unknown fixture purpose"),
        };
        Binding {
            scope,
            record: identity,
        }
    }

    fn object(&self) -> SealedObject {
        SealedObject {
            bytes: decode(&self.object_hex),
            integrity: ObjectIntegrity {
                ciphertext_bytes: self.ciphertext_bytes,
                ciphertext_sha256: decode(&self.ciphertext_sha256).try_into().unwrap(),
            },
        }
    }
}

struct TestRing<'a> {
    entries: Vec<(KekRef<'a>, Zeroizing<[u8; 32]>)>,
}

impl KekRing for TestRing<'_> {
    fn current(&self) -> Option<KekGeneration<'_>> {
        self.entries.last().map(|(reference, key)| KekGeneration {
            reference: *reference,
            key,
        })
    }

    fn readable(&self, reference: KekRef<'_>) -> Option<&Zeroizing<[u8; 32]>> {
        self.entries
            .iter()
            .find(|(candidate, _)| *candidate == reference)
            .map(|(_, key)| key)
    }
}

type Calls = Vec<(bool, String, BTreeMap<String, String>)>;

struct TestKms<'a> {
    key: Option<Zeroizing<[u8; 32]>>,
    nonce: Option<[u8; NONCE]>,
    replica: Option<(&'a str, &'a str)>,
    reported_arn: Option<&'a str>,
    calls: Mutex<Calls>,
}

impl TestKms<'_> {
    fn aad(&self, is_encrypt: bool, arn: &str, context: &KmsContext<'_>) -> Vec<u8> {
        let sorted: BTreeMap<&str, &str> = context.entries().into_iter().collect();
        self.calls.lock().unwrap().push((
            is_encrypt,
            arn.to_owned(),
            sorted
                .iter()
                .map(|(&k, &v)| (k.to_owned(), v.to_owned()))
                .collect(),
        ));
        let original = self
            .replica
            .filter(|(replica, _)| *replica == arn)
            .map_or(arn, |(_, original)| original);
        let mut fields = vec![original.as_bytes()];
        fields.extend(
            sorted
                .into_iter()
                .flat_map(|(key, value)| [key.as_bytes(), value.as_bytes()]),
        );
        frame(&fields)
    }
}

#[async_trait]
impl Kms for TestKms<'_> {
    async fn encrypt(
        &self,
        arn: &str,
        context: &KmsContext<'_>,
        dek: &[u8; 32],
    ) -> Result<KmsEncrypted, KmsError> {
        let aad = self.aad(true, arn, context);
        let key = self.key.as_ref().ok_or(KmsError)?;
        let nonce = self
            .nonce
            .map_or_else(|| random(&mut OsRng).map_err(|_| KmsError), Ok)?;
        let mut ciphertext = Vec::with_capacity(NONCE + 32 + TAG);
        ciphertext.extend_from_slice(&nonce);
        ciphertext.extend_from_slice(dek);
        let tag = encrypt(key, &nonce, &aad, &mut ciphertext[NONCE..]).map_err(|_| KmsError)?;
        ciphertext.extend_from_slice(&tag);
        Ok(KmsEncrypted {
            key_arn: self.reported_arn.unwrap_or(arn).to_owned(),
            ciphertext,
        })
    }

    async fn decrypt(
        &self,
        arn: &str,
        context: &KmsContext<'_>,
        ciphertext: &[u8],
    ) -> Result<KmsDecrypted, KmsError> {
        let aad = self.aad(false, arn, context);
        let key = self.key.as_ref().ok_or(KmsError)?;
        let (nonce, ciphertext) = ciphertext.split_first_chunk().ok_or(KmsError)?;
        let plaintext = decrypt(key, nonce, &aad, ciphertext).map_err(|_| KmsError)?;
        let mut dek = Zeroizing::new([0; 32]);
        dek.copy_from_slice(&plaintext);
        Ok(KmsDecrypted {
            key_arn: self.reported_arn.unwrap_or(arn).to_owned(),
            dek,
        })
    }
}

struct FixtureRng<'a>(&'a [u8]);

impl CryptoRng for FixtureRng<'_> {}

impl RngCore for FixtureRng<'_> {
    fn next_u32(&mut self) -> u32 {
        unreachable!()
    }
    fn next_u64(&mut self) -> u64 {
        unreachable!()
    }
    fn fill_bytes(&mut self, out: &mut [u8]) {
        let (bytes, rest) = self.0.split_at(out.len());
        out.copy_from_slice(bytes);
        self.0 = rest;
    }
    fn try_fill_bytes(&mut self, out: &mut [u8]) -> Result<(), aes_gcm::aead::rand_core::Error> {
        self.fill_bytes(out);
        Ok(())
    }
}

fn check_payload(got: Payload<'_>, expected: Payload<'_>) {
    match (got, expected) {
        (Payload::State(got), Payload::State(expected))
        | (Payload::PlanText(got), Payload::PlanText(expected)) => {
            assert_eq!(got, expected);
        }
        (
            Payload::Plan {
                binary: got,
                lockfile: got_lock,
            },
            Payload::Plan {
                binary: expected,
                lockfile: expected_lock,
            },
        ) => {
            assert_eq!(got, expected);
            assert_eq!(got_lock, expected_lock);
        }
        _ => panic!("wrong payload purpose"),
    }
}

#[tokio::test]
async fn all_purposes_open_and_seal_the_independent_golden_bytes() {
    let fx = fixture();
    let scope = fx.scope();
    assert_eq!(scope, ScopeId::parse(&fx.scope_id).unwrap());
    for vector in &fx.vectors {
        let binding = vector.binding(&scope);
        let object = vector.object();
        let payload = decode(&vector.payload_hex);
        let lockfile = vector.lockfile_hex.as_deref().map(decode);
        let payload = match binding.record.purpose() {
            Purpose::State => Payload::State(&payload),
            Purpose::Plan => Payload::Plan {
                binary: &payload,
                lockfile: lockfile.as_deref(),
            },
            Purpose::PlanText => Payload::PlanText(&payload),
        };
        let mut kms = fx.kms();
        let fake_kms_blob = decode(&vector.fake_kms_blob_hex);
        kms.nonce = Some(*fake_kms_blob.first_chunk().unwrap());
        let ring = fx.ring();
        let read = KmsRead::Scoped(fx.policy());
        let opened = open(&kms, &ring, read, binding, &object.bytes, object.integrity)
            .await
            .unwrap();
        check_payload(opened.payload(), payload);
        let random_bytes: Vec<_> = [
            &vector.dek_hex,
            &vector.body_nonce_hex,
            &vector.wrap_salt_hex,
            &vector.wrap_nonce_hex,
        ]
        .into_iter()
        .flat_map(|hex| decode(hex))
        .collect();
        let rebuilt = seal_with_rng(
            &kms,
            &ring,
            fx.policy(),
            binding,
            payload,
            &mut FixtureRng(&random_bytes),
        )
        .await
        .unwrap();
        assert_eq!(rebuilt.bytes, object.bytes);
        assert_eq!(rebuilt.integrity, object.integrity);
        assert_eq!(
            *kms.calls.lock().unwrap(),
            [
                (false, fx.kms_arn.clone(), vector.kms_context.clone()),
                (true, fx.kms_arn.clone(), vector.kms_context.clone()),
            ]
        );
    }
}

#[tokio::test]
async fn every_purpose_rejects_the_portable_negative_vectors() {
    let fx = fixture();
    let scope = fx.scope();
    for vector in &fx.vectors {
        for case in &vector.rejections {
            let other_scope = case
                .scope_id
                .as_deref()
                .map(ScopeId::parse)
                .transpose()
                .unwrap();
            let binding = vector.binding(other_scope.as_ref().unwrap_or(&scope));
            let policy = KmsPolicy {
                current_arn: case.kms_arn.as_deref().unwrap_or(&fx.kms_arn),
                ..fx.policy()
            };
            let mut ring = fx.ring();
            if let Some(version) = &case.kek_version {
                ring.entries[0].0.version = version;
            }
            if case.kek_available == Some(false) {
                ring.entries.clear();
            }
            let mut kms = fx.kms();
            if case.kms_available == Some(false) {
                kms.key = None;
            }
            let original = vector.object();
            let bytes = case.object_hex.as_deref().map(decode);
            let integrity = ObjectIntegrity {
                ciphertext_bytes: case
                    .ciphertext_bytes
                    .unwrap_or(original.integrity.ciphertext_bytes),
                ciphertext_sha256: case
                    .ciphertext_sha256
                    .as_deref()
                    .map(|hex| decode(hex).try_into().unwrap())
                    .unwrap_or(original.integrity.ciphertext_sha256),
            };
            let expected = match case.error {
                RejectionError::Binding => Error::Binding,
                RejectionError::KmsKey => Error::KmsKey,
                RejectionError::KekUnavailable => Error::KekUnavailable,
                RejectionError::Kms => Error::Kms(KmsError),
                RejectionError::Authentication => Error::Authentication,
            };
            let result = open(
                &kms,
                &ring,
                KmsRead::Scoped(policy),
                binding,
                bytes.as_deref().unwrap_or(&original.bytes),
                integrity,
            )
            .await;
            assert_eq!(
                result.err(),
                Some(expected),
                "{} / {}",
                vector.purpose,
                case.name
            );
        }
    }
}

#[tokio::test]
async fn a_plan_preserves_absent_empty_and_nonempty_lockfiles() {
    let fx = fixture();
    let scope = fx.scope();
    let binding = fx.vectors[1].binding(&scope);
    let kms = fx.kms();
    let ring = fx.ring();
    let policy = fx.policy();
    for lockfile in [None, Some(&b""[..]), Some(&b"\nlock\r\n"[..])] {
        let payload = Payload::Plan {
            binary: b"\x00\xff",
            lockfile,
        };
        let first = seal(&kms, &ring, policy, binding, payload).await.unwrap();
        let second = seal(&kms, &ring, policy, binding, payload).await.unwrap();
        assert_ne!(parts(&first.bytes)[11], parts(&second.bytes)[11]);
        assert_ne!(parts(&first.bytes)[8], parts(&second.bytes)[8]);
        let opened = open(
            &kms,
            &ring,
            KmsRead::Scoped(policy),
            binding,
            &first.bytes,
            first.integrity,
        )
        .await
        .unwrap();
        check_payload(opened.payload(), payload);
    }
}

fn parts(mut bytes: &[u8]) -> [&[u8]; 13] {
    std::array::from_fn(|_| {
        let (len, rest) = bytes.split_first_chunk().unwrap();
        let (part, rest) = rest.split_at(u32::from_be_bytes(*len) as usize);
        bytes = rest;
        part
    })
}

#[tokio::test]
async fn untrusted_references_bindings_and_keys_are_rejected_before_kms() {
    let fx = fixture();
    let scope = fx.scope();
    let other_scope = ScopeId::from_uuids(Uuid::nil(), Uuid::nil(), Uuid::nil(), Uuid::nil());
    let vector = &fx.vectors[0];
    let binding = vector.binding(&scope);
    let object = vector.object();
    let kms = fx.kms();
    let mut ring = fx.ring();
    let read = KmsRead::Scoped(fx.policy());

    for wrong in [
        vector.binding(&other_scope),
        fx.vectors[1].binding(&scope),
        Binding {
            scope: &scope,
            record: RecordIdentity::State {
                record: Uuid::nil(),
            },
        },
    ] {
        assert_eq!(
            open(&kms, &ring, read, wrong, &object.bytes, object.integrity)
                .await
                .err(),
            Some(Error::Binding)
        );
    }
    for expected in [
        ObjectIntegrity {
            ciphertext_bytes: 0,
            ..object.integrity
        },
        ObjectIntegrity {
            ciphertext_sha256: [0; 32],
            ..object.integrity
        },
    ] {
        assert_eq!(
            open(&kms, &ring, read, binding, &object.bytes, expected)
                .await
                .err(),
            Some(Error::Integrity)
        );
    }
    let wrong = KmsRead::Scoped(KmsPolicy {
        current_arn: REPLACEMENT,
        historical_arns: &[],
    });
    assert_eq!(
        open(&kms, &ring, wrong, binding, &object.bytes, object.integrity)
            .await
            .err(),
        Some(Error::KmsKey)
    );
    let mut fields = parts(&object.bytes);
    fields[5] = b"arn:aws:kms:eu-west-1:000000000000:alias/test";
    let alias = sealed(frame(&fields));
    assert_eq!(
        open(&kms, &ring, read, binding, &alias.bytes, alias.integrity)
            .await
            .err(),
        Some(Error::KmsKey)
    );

    ring.entries[0].0.version = "other-version";
    assert_eq!(
        open(&kms, &ring, read, binding, &object.bytes, object.integrity)
            .await
            .err(),
        Some(Error::KekUnavailable)
    );
    ring.entries.clear();
    assert_eq!(
        open(&kms, &ring, read, binding, &object.bytes, object.integrity)
            .await
            .err(),
        Some(Error::KekUnavailable)
    );
    assert!(kms.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn well_shaped_tampering_still_fails_layer_authentication() {
    let fx = fixture();
    let scope = fx.scope();
    let object = fx.vectors[0].object();
    let binding = fx.vectors[0].binding(&scope);
    let mut kms = fx.kms();
    let mut ring = fx.ring();
    let read = KmsRead::Scoped(KmsPolicy {
        historical_arns: &[REPLACEMENT],
        ..fx.policy()
    });

    for field in [8, 9, 10, 11, 12] {
        let mut fields = parts(&object.bytes);
        let mut changed = fields[field].to_vec();
        changed[0] ^= 1;
        fields[field] = &changed;
        let tampered = sealed(frame(&fields));
        assert_eq!(
            open(
                &kms,
                &ring,
                read,
                binding,
                &tampered.bytes,
                tampered.integrity
            )
            .await
            .err(),
            Some(Error::Authentication)
        );
    }
    let mut fields = parts(&object.bytes);
    fields[5] = REPLACEMENT.as_bytes();
    let tampered = sealed(frame(&fields));
    assert_eq!(
        open(
            &kms,
            &ring,
            read,
            binding,
            &tampered.bytes,
            tampered.integrity
        )
        .await
        .err(),
        Some(Error::Authentication)
    );
    assert_eq!(kms.calls.lock().unwrap().len(), 2);

    let identity = binding.record.encode().unwrap();
    let parsed = Object::parse(&object.bytes, object.integrity, binding, &identity).unwrap();
    let wrong_kms_context = decode(&fx.vectors[1].fake_kms_blob_hex);
    let swapped = replace_wrap(
        &parsed,
        &fx.kms_arn,
        ring.current().unwrap(),
        &wrong_kms_context,
    )
    .unwrap();
    assert_eq!(
        open(
            &kms,
            &ring,
            read,
            binding,
            &swapped.bytes,
            swapped.integrity
        )
        .await
        .err(),
        Some(Error::Kms(KmsError))
    );

    kms.key = None;
    assert_eq!(
        open(&kms, &ring, read, binding, &object.bytes, object.integrity)
            .await
            .err(),
        Some(Error::Kms(KmsError))
    );
    ring.entries[0].1[0] ^= 1;
    assert_eq!(
        open(&kms, &ring, read, binding, &object.bytes, object.integrity)
            .await
            .err(),
        Some(Error::Authentication)
    );
}

#[tokio::test]
async fn framing_rejects_truncation_trailing_data_and_oversize_claims() {
    let fx = fixture();
    let scope = fx.scope();
    let vector = &fx.vectors[0];
    let binding = vector.binding(&scope);
    let object = vector.object();
    let kms = fx.kms();
    let ring = fx.ring();
    let read = KmsRead::Scoped(fx.policy());
    for len in 0..object.bytes.len() {
        let truncated = sealed(object.bytes[..len].to_vec());
        assert_eq!(
            open(
                &kms,
                &ring,
                read,
                binding,
                &truncated.bytes,
                truncated.integrity
            )
            .await
            .err(),
            Some(Error::Malformed)
        );
    }
    let trailing = sealed([object.bytes.as_slice(), &[0]].concat());
    assert_eq!(
        open(
            &kms,
            &ring,
            read,
            binding,
            &trailing.bytes,
            trailing.integrity
        )
        .await
        .err(),
        Some(Error::Malformed)
    );
    let mut fields = parts(&object.bytes);
    let huge = (MAX_PAYLOAD_BYTES as u64 + 1).to_be_bytes();
    fields[4] = &huge;
    let oversized = sealed(frame(&fields));
    assert_eq!(
        open(
            &kms,
            &ring,
            read,
            binding,
            &oversized.bytes,
            oversized.integrity
        )
        .await
        .err(),
        Some(Error::TooLarge)
    );
    let reference = ObjectIntegrity {
        ciphertext_bytes: MAX_OBJECT_BYTES as u64 + 1,
        ..object.integrity
    };
    assert_eq!(
        open(&kms, &ring, read, binding, &object.bytes, reference)
            .await
            .err(),
        Some(Error::TooLarge)
    );
    assert!(kms.calls.lock().unwrap().is_empty());
    for bad_plan in [
        frame(&[b"plan", &[0], b"lock"]),
        frame(&[b"plan", &[2], b""]),
        frame(&[b"plan", &[1], b"", b""]),
    ] {
        assert_eq!(
            OpenedPayload::new(Purpose::Plan, Zeroizing::new(bad_plan)).err(),
            Some(Error::Malformed)
        );
    }
}

#[tokio::test]
async fn rotation_changes_only_the_wrap_and_cold_readers_use_exact_retained_keys() {
    let fx = fixture();
    let scope = fx.scope();
    let object = fx.vectors[0].object();
    let binding = fx.vectors[0].binding(&scope);
    let kms = fx.kms();
    let mut ring = fx.ring();
    ring.entries.push((
        KekRef {
            id: &fx.kek_id,
            version: "test-version-2",
        },
        Zeroizing::new([0xf0; 32]),
    ));
    let kek_rotated =
        rewrap_kek(&ring, fx.policy(), binding, &object.bytes, object.integrity).unwrap();
    let old_parts = parts(&object.bytes);
    let new_parts = parts(&kek_rotated.bytes);
    assert_eq!(&old_parts[11..], &new_parts[11..]);
    assert_eq!(&old_parts[..7], &new_parts[..7]);
    assert_ne!(&old_parts[7..11], &new_parts[7..11]);

    let rotation = KmsPolicy {
        current_arn: REPLACEMENT,
        historical_arns: &[&fx.kms_arn],
    };
    let kms_rotated = rewrap_kms(
        &kms,
        &ring,
        rotation,
        binding,
        &kek_rotated.bytes,
        kek_rotated.integrity,
    )
    .await
    .unwrap();
    assert_eq!(&old_parts[11..], &parts(&kms_rotated.bytes)[11..]);
    assert_eq!(parts(&kms_rotated.bytes)[5], REPLACEMENT.as_bytes());
    assert_eq!(
        kms.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(enc, arn, _)| (*enc, arn.as_str()))
            .collect::<Vec<_>>(),
        [(false, fx.kms_arn.as_str()), (true, REPLACEMENT)]
    );
    assert_eq!(
        rewrap_kms(
            &kms,
            &ring,
            fx.policy(),
            binding,
            &object.bytes,
            object.integrity
        )
        .await
        .err(),
        Some(Error::KmsKey)
    );

    let cold_kms = fx.kms();
    let cold_ring = fx.ring();
    let read = KmsRead::Scoped(rotation);
    let original = open(
        &cold_kms,
        &cold_ring,
        read,
        binding,
        &object.bytes,
        object.integrity,
    )
    .await
    .unwrap();
    let newest = open(
        &cold_kms,
        &ring,
        read,
        binding,
        &kms_rotated.bytes,
        kms_rotated.integrity,
    )
    .await
    .unwrap();
    check_payload(newest.payload(), original.payload());
}

#[tokio::test]
async fn replica_use_requires_the_pinned_original_and_exact_response_arn() {
    let fx = fixture();
    let scope = fx.scope();
    let object = fx.vectors[0].object();
    let binding = fx.vectors[0].binding(&scope);
    let mut kms = fx.kms();
    kms.replica = Some((REPLICA, &fx.kms_arn));
    let ring = fx.ring();
    let read = KmsRead::RecoveryReplica {
        original_arn: &fx.kms_arn,
        replica_arn: REPLICA,
    };
    let recovered = open(&kms, &ring, read, binding, &object.bytes, object.integrity)
        .await
        .unwrap();
    assert_eq!(kms.calls.lock().unwrap()[0].1, REPLICA);
    check_payload(
        recovered.payload(),
        Payload::State(&decode(&fx.vectors[0].payload_hex)),
    );
    let not_allowed = KmsRead::RecoveryReplica {
        original_arn: REPLACEMENT,
        replica_arn: REPLICA,
    };
    assert_eq!(
        open(
            &kms,
            &ring,
            not_allowed,
            binding,
            &object.bytes,
            object.integrity
        )
        .await
        .err(),
        Some(Error::KmsKey)
    );
    kms.reported_arn = Some(&fx.kms_arn);
    assert_eq!(
        open(&kms, &ring, read, binding, &object.bytes, object.integrity)
            .await
            .err(),
        Some(Error::KmsResponse)
    );
    kms.reported_arn = Some(REPLACEMENT);
    assert_eq!(
        seal(&kms, &ring, fx.policy(), binding, recovered.payload())
            .await
            .err(),
        Some(Error::KmsResponse)
    );
}
