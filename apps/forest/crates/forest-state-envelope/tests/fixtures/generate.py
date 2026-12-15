"""Generate synthetic C2 interoperability vectors with Python cryptography."""

import hashlib
import json
from pathlib import Path
from uuid import UUID

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from cryptography.hazmat.primitives.kdf.hkdf import HKDF


def frame(*fields):
    return b"".join(len(field).to_bytes(4, "big") + field for field in fields)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def rejection_vectors(object_fields, scope, arn, kek_version):
    results = [
        {"name": "wrong_scope", "scope_id": ("0" if scope[0] != "0" else "1") + scope[1:],
         "error": "binding"},
        {"name": "wrong_arn", "kms_arn": arn[:-1] + "2", "error": "kms_key"},
        {"name": "wrong_kek_version", "kek_version": kek_version[:-1] + "2", "error": "kek_unavailable"},
        {"name": "missing_kek", "kek_available": False, "error": "kek_unavailable"},
        {"name": "missing_kms", "kms_available": False, "error": "kms"},
    ]
    for name, field in (("tampered_wrap", 10), ("tampered_body", 12)):
        fields = list(object_fields)
        value = fields[field]
        fields[field] = value[:-1] + bytes([value[-1] ^ 1])
        obj = frame(*fields)
        results.append({"name": name, "object_hex": obj.hex(), "ciphertext_sha256": digest(obj),
                        "ciphertext_bytes": len(obj), "error": "authentication"})
    return results


def vector(index, purpose, scope, keys):
    version = b"\x02"
    record = UUID(int=0x100 + index)
    intent = UUID(int=0x200 + index) if purpose != "state" else None
    slot = {"state": None, "plan": "infra/root", "plan_text": "evidence/π"}[purpose]
    identity = frame(record.bytes) if intent is None else frame(record.bytes, intent.bytes, slot.encode())
    arn, kek_id, kek_version, kek, fake_kms_key = keys
    payload = b"\x00fixture\xff\n" + bytes([index])
    lockfile = b"# fixture\r\n" if purpose == "plan" else None
    encoded = payload if lockfile is None else frame(payload, b"\x01", lockfile)
    size = len(encoded).to_bytes(8, "big")
    body_aad = frame(b"forest/terraform-body", version, purpose.encode(), scope.encode(), identity, size)
    context = {"forest:format": "2", "forest:scope": scope, "forest:purpose": purpose, "forest:record": digest(identity)}

    dek = bytes(range(32 * index, 32 * (index + 1)))
    body_nonce = bytes([index + 8]) * 12
    fake_kms_nonce = bytes([index + 16]) * 12
    wrap_salt = bytes([index + 24]) * 32
    wrap_nonce = bytes([index + 32]) * 12
    kms_aad = frame(arn.encode(), *(part.encode() for pair in sorted(context.items()) for part in pair))
    kms_blob = fake_kms_nonce + AESGCM(fake_kms_key).encrypt(fake_kms_nonce, dek, kms_aad)
    wrap_key = HKDF(algorithm=hashes.SHA256(), length=32, salt=wrap_salt,
                    info=frame(b"forest/terraform-kek/v2", scope.encode(), identity)).derive(kek)
    wrap_aad = frame(b"forest/terraform-wrap", body_aad, arn.encode(), kek_id.encode(), kek_version.encode())
    wrapper = AESGCM(wrap_key).encrypt(wrap_nonce, kms_blob, wrap_aad)
    body = AESGCM(dek).encrypt(body_nonce, encoded, body_aad)
    fields = (version, purpose.encode(), scope.encode(), identity, size, arn.encode(),
              kek_id.encode(), kek_version.encode(), wrap_salt, wrap_nonce, wrapper, body_nonce, body)
    obj = frame(*fields)
    return {"purpose": purpose, "record": str(record), "intent": str(intent) if intent else None,
            "root_or_slot": slot, "payload_hex": payload.hex(),
            "lockfile_hex": lockfile.hex() if lockfile is not None else None,
            "dek_hex": dek.hex(), "body_nonce_hex": body_nonce.hex(), "wrap_salt_hex": wrap_salt.hex(),
            "wrap_nonce_hex": wrap_nonce.hex(), "fake_kms_blob_hex": kms_blob.hex(), "kms_context": context,
            "object_hex": obj.hex(), "ciphertext_sha256": digest(obj), "ciphertext_bytes": len(obj),
            "rejections": rejection_vectors(fields, scope, arn, kek_version)}


def generate():
    scopes = [UUID(int=index) for index in range(1, 5)]
    scope = digest(frame(b"forest/state-scope/v1", *(value.bytes for value in scopes)))
    keys = ("arn:aws:kms:eu-west-1:000000000000:key/mrk-00000000000000000000000000000001",
            "test-nonprod-g1", "00000000-0000-0000-0000-000000000001", bytes([0xab]) * 32, bytes([0xcd]) * 32)
    arn, kek_id, kek_version, kek, fake_kms_key = keys
    return {"scope_uuids": [str(value) for value in scopes], "scope_id": scope,
            "kms_arn": arn, "kek_id": kek_id, "kek_version": kek_version,
            "kek_hex": kek.hex(), "fake_kms_key_hex": fake_kms_key.hex(),
            "vectors": [vector(index, purpose, scope, keys)
                        for index, purpose in enumerate(("state", "plan", "plan_text"))]}


if __name__ == "__main__":
    Path(__file__).with_name("envelope-v2.json").write_text(json.dumps(generate(), indent=2) + "\n")
