use std::{ops::Range, str};

use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{Error, KekRef, ObjectIntegrity, SealedObject};

pub(crate) const VERSION: [u8; 1] = [2];
pub(crate) const NONCE: usize = 12;
pub(crate) const SALT: usize = 32;
pub(crate) const TAG: usize = 16;
pub(crate) const MAX_KMS_BLOB: usize = 6144;
pub(crate) const MAX_ARN: usize = 2048;
const MAX_KEK_ID: usize = 2048;
const MAX_KEK_VERSION: usize = 64;
const MAX_ROOT_OR_SLOT: usize = 4096;
const MAX_IDENTITY: usize = 3 * 4 + 2 * 16 + MAX_ROOT_OR_SLOT;
const OBJECT_OVERHEAD: usize = 13 * 4
    + 1
    + "plan_text".len()
    + 64
    + MAX_IDENTITY
    + 8
    + MAX_ARN
    + MAX_KEK_ID
    + MAX_KEK_VERSION
    + SALT
    + NONCE
    + MAX_KMS_BLOB
    + TAG
    + NONCE
    + TAG;

/// Fixed allocation limit, including plan framing and any lockfile.
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;
/// Reject larger objects before allocating a download buffer.
pub const MAX_OBJECT_BYTES: usize = MAX_PAYLOAD_BYTES + OBJECT_OVERHEAD;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    State,
    Plan,
    PlanText,
}

impl Purpose {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::Plan => "plan",
            Self::PlanText => "plan_text",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScopeId(String);

impl ScopeId {
    pub fn from_uuids(org: Uuid, environment: Uuid, project: Uuid, binding: Uuid) -> Self {
        Self(hex::encode(Sha256::digest(frame(&[
            b"forest/state-scope/v1",
            org.as_bytes(),
            environment.as_bytes(),
            project.as_bytes(),
            binding.as_bytes(),
        ]))))
    }

    pub fn parse(hex: &str) -> Result<Self, Error> {
        if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(Error::InvalidInput);
        }
        Ok(Self(hex.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The root or evidence slot is the caller's canonical name, compared byte-for-byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordIdentity<'a> {
    State {
        record: Uuid,
    },
    Plan {
        record: Uuid,
        intent: Uuid,
        root: &'a str,
    },
    PlanText {
        record: Uuid,
        intent: Uuid,
        slot: &'a str,
    },
}

impl RecordIdentity<'_> {
    pub const fn purpose(self) -> Purpose {
        match self {
            Self::State { .. } => Purpose::State,
            Self::Plan { .. } => Purpose::Plan,
            Self::PlanText { .. } => Purpose::PlanText,
        }
    }

    pub(crate) fn encode(self) -> Result<Vec<u8>, Error> {
        match self {
            Self::State { record } => Ok(frame(&[record.as_bytes()])),
            Self::Plan {
                record,
                intent,
                root,
            }
            | Self::PlanText {
                record,
                intent,
                slot: root,
            } => {
                if root.len() > MAX_ROOT_OR_SLOT {
                    return Err(Error::TooLarge);
                }
                Ok(frame(&[
                    record.as_bytes(),
                    intent.as_bytes(),
                    root.as_bytes(),
                ]))
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Binding<'a> {
    pub scope: &'a ScopeId,
    pub record: RecordIdentity<'a>,
}

#[derive(Clone, Copy)]
pub enum Payload<'a> {
    State(&'a [u8]),
    Plan {
        binary: &'a [u8],
        lockfile: Option<&'a [u8]>,
    },
    PlanText(&'a [u8]),
}

impl Payload<'_> {
    pub const fn purpose(self) -> Purpose {
        match self {
            Self::State(_) => Purpose::State,
            Self::Plan { .. } => Purpose::Plan,
            Self::PlanText(_) => Purpose::PlanText,
        }
    }

    pub(crate) fn encode(self) -> Result<Zeroizing<Vec<u8>>, Error> {
        let marker;
        let (size, fields) = match self {
            Self::State(bytes) | Self::PlanText(bytes) => {
                (Some(bytes.len()), [bytes, &[][..], &[][..]])
            }
            Self::Plan { binary, lockfile } => {
                marker = [u8::from(lockfile.is_some())];
                (
                    binary
                        .len()
                        .checked_add(lockfile.map_or(0, <[u8]>::len))
                        .and_then(|n| n.checked_add(13)),
                    [binary, &marker, lockfile.unwrap_or_default()],
                )
            }
        };
        let size = size
            .filter(|&n| n <= MAX_PAYLOAD_BYTES)
            .ok_or(Error::TooLarge)?;
        // Reserve headroom so the sealed body can become the object without a second body allocation.
        let mut bytes = Zeroizing::new(Vec::with_capacity(size + OBJECT_OVERHEAD));
        if self.purpose() == Purpose::Plan {
            append_frame(&mut bytes, &fields);
        } else {
            bytes.extend_from_slice(fields[0]);
        }
        Ok(bytes)
    }
}

pub struct OpenedPayload {
    bytes: Zeroizing<Vec<u8>>,
    layout: Layout,
}

enum Layout {
    State,
    Plan {
        binary: Range<usize>,
        lockfile: Option<Range<usize>>,
    },
    PlanText,
}

impl OpenedPayload {
    pub(crate) fn new(purpose: Purpose, bytes: Zeroizing<Vec<u8>>) -> Result<Self, Error> {
        let layout = match purpose {
            Purpose::State => Layout::State,
            Purpose::PlanText => Layout::PlanText,
            Purpose::Plan => {
                let mut fields = Fields(&bytes);
                let plan = fields.take(MAX_PAYLOAD_BYTES)?;
                let [present] = fields.fixed()?;
                let lockfile = fields.take(MAX_PAYLOAD_BYTES)?;
                fields.finish()?;
                let lock = 13 + plan.len();
                let lockfile = match present {
                    0 if lockfile.is_empty() => None,
                    1 => Some(lock..lock + lockfile.len()),
                    _ => return Err(Error::Malformed),
                };
                Layout::Plan {
                    binary: 4..4 + plan.len(),
                    lockfile,
                }
            }
        };
        Ok(Self { bytes, layout })
    }

    pub fn payload(&self) -> Payload<'_> {
        match &self.layout {
            Layout::State => Payload::State(&self.bytes),
            Layout::Plan { binary, lockfile } => Payload::Plan {
                binary: &self.bytes[binary.clone()],
                lockfile: lockfile.clone().map(|range| &self.bytes[range]),
            },
            Layout::PlanText => Payload::PlanText(&self.bytes),
        }
    }
}

pub(crate) fn frame(fields: &[&[u8]]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(fields.iter().map(|field| 4 + field.len()).sum());
    append_frame(&mut bytes, fields);
    bytes
}

fn append_frame(bytes: &mut Vec<u8>, fields: &[&[u8]]) {
    for field in fields {
        let size = u32::try_from(field.len()).expect("frame fields are bounded before encoding");
        bytes.extend_from_slice(&size.to_be_bytes());
        bytes.extend_from_slice(field);
    }
}

struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, max: usize) -> Result<&'a [u8], Error> {
        let (size, rest) = self.0.split_first_chunk().ok_or(Error::Malformed)?;
        let size = u32::from_be_bytes(*size) as usize;
        if size > max {
            return Err(Error::TooLarge);
        }
        let (value, rest) = rest.split_at_checked(size).ok_or(Error::Malformed)?;
        self.0 = rest;
        Ok(value)
    }

    fn fixed<const N: usize>(&mut self) -> Result<&'a [u8; N], Error> {
        self.take(N)?.try_into().map_err(|_| Error::Malformed)
    }

    fn text(&mut self, max: usize) -> Result<&'a str, Error> {
        str::from_utf8(self.take(max)?).map_err(|_| Error::Malformed)
    }

    fn finish(self) -> Result<(), Error> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Error::Malformed)
        }
    }
}

pub(crate) struct Body<'a> {
    pub purpose: Purpose,
    pub scope: &'a ScopeId,
    pub identity: &'a [u8],
    pub size: usize,
    pub nonce: &'a [u8; NONCE],
}

impl Body<'_> {
    pub fn aad(&self) -> Vec<u8> {
        frame(&[
            b"forest/terraform-body",
            &VERSION,
            self.purpose.as_str().as_bytes(),
            self.scope.as_str().as_bytes(),
            self.identity,
            &(self.size as u64).to_be_bytes(),
        ])
    }
}

pub(crate) struct Wrap<'a> {
    pub arn: &'a str,
    pub kek: KekRef<'a>,
    pub salt: &'a [u8; SALT],
    pub nonce: &'a [u8; NONCE],
    pub ciphertext: &'a [u8],
}

pub(crate) struct Object<'a> {
    pub body: Body<'a>,
    pub wrap: Wrap<'a>,
    pub ciphertext: &'a [u8],
}

impl<'a> Object<'a> {
    pub fn parse(
        bytes: &'a [u8],
        expected: ObjectIntegrity,
        binding: Binding<'a>,
        identity: &'a [u8],
    ) -> Result<Self, Error> {
        check_reference(bytes, expected)?;
        let mut fields = Fields(bytes);
        if fields.fixed::<1>()? != &VERSION {
            return Err(Error::Malformed);
        }
        let purpose = binding.record.purpose();
        read_binding(&mut fields, purpose, binding.scope, identity)?;
        let size = read_size(&mut fields)?;
        let wrap = read_wrap(&mut fields)?;
        let nonce = fields.fixed()?;
        let ciphertext = fields.take(MAX_PAYLOAD_BYTES + TAG)?;
        fields.finish()?;
        check_shape(&wrap, ciphertext, size)?;
        Ok(Self {
            body: Body {
                purpose,
                scope: binding.scope,
                identity,
                size,
                nonce,
            },
            wrap,
            ciphertext,
        })
    }
}

fn check_reference(bytes: &[u8], expected: ObjectIntegrity) -> Result<(), Error> {
    if bytes.len() > MAX_OBJECT_BYTES || expected.ciphertext_bytes > MAX_OBJECT_BYTES as u64 {
        return Err(Error::TooLarge);
    }
    if expected.ciphertext_bytes != bytes.len() as u64
        || expected.ciphertext_sha256 != digest(bytes)
    {
        return Err(Error::Integrity);
    }
    Ok(())
}

fn read_binding(
    fields: &mut Fields<'_>,
    purpose: Purpose,
    scope: &ScopeId,
    identity: &[u8],
) -> Result<(), Error> {
    let bound = fields.text("plan_text".len())? == purpose.as_str()
        && fields.text(64)? == scope.as_str()
        && fields.take(MAX_IDENTITY)? == identity;
    if bound { Ok(()) } else { Err(Error::Binding) }
}

fn read_size(fields: &mut Fields<'_>) -> Result<usize, Error> {
    let size = u64::from_be_bytes(*fields.fixed()?);
    if size > MAX_PAYLOAD_BYTES as u64 {
        return Err(Error::TooLarge);
    }
    Ok(size as usize)
}

fn read_wrap<'a>(fields: &mut Fields<'a>) -> Result<Wrap<'a>, Error> {
    Ok(Wrap {
        arn: fields.text(MAX_ARN)?,
        kek: KekRef {
            id: fields.text(MAX_KEK_ID)?,
            version: fields.text(MAX_KEK_VERSION)?,
        },
        salt: fields.fixed()?,
        nonce: fields.fixed()?,
        ciphertext: fields.take(MAX_KMS_BLOB + TAG)?,
    })
}

fn check_shape(wrap: &Wrap<'_>, ciphertext: &[u8], size: usize) -> Result<(), Error> {
    let sound = wrap.ciphertext.len() > TAG
        && ciphertext.len() == size + TAG
        && !wrap.kek.id.is_empty()
        && !wrap.kek.version.is_empty();
    if sound { Ok(()) } else { Err(Error::Malformed) }
}

impl Wrap<'_> {
    pub fn header(&self, body: &Body<'_>) -> Vec<u8> {
        let mut header = frame(&[
            &VERSION,
            body.purpose.as_str().as_bytes(),
            body.scope.as_str().as_bytes(),
            body.identity,
            &(body.size as u64).to_be_bytes(),
            self.arn.as_bytes(),
            self.kek.id.as_bytes(),
            self.kek.version.as_bytes(),
            self.salt,
            self.nonce,
            self.ciphertext,
            body.nonce,
        ]);
        header.extend_from_slice(&((body.size + TAG) as u32).to_be_bytes());
        header
    }
}

pub(crate) fn validate_kek(kek: KekRef<'_>) -> Result<(), Error> {
    if kek.id.is_empty() || kek.version.is_empty() {
        Err(Error::InvalidInput)
    } else if kek.id.len() > MAX_KEK_ID || kek.version.len() > MAX_KEK_VERSION {
        Err(Error::TooLarge)
    } else {
        Ok(())
    }
}

pub(crate) fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub(crate) fn sealed(bytes: Vec<u8>) -> SealedObject {
    let integrity = ObjectIntegrity {
        ciphertext_bytes: bytes.len() as u64,
        ciphertext_sha256: digest(&bytes),
    };
    SealedObject { bytes, integrity }
}
