---
type: Decision
title: Terraform state and saved plans use a nested two-key envelope
description: A shared codec binds exact Terraform bytes to an immutable record and requires both its scope KMS key and an exact class KEK version to open them.
resource: https://github.com/understory-io/forest/pull/466
tags: [terraform, state, security, recovery]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-15T13:30:00Z }
---

Status: historical design. Forest no longer ships the standalone codec and
did not deploy it for live Terraform state or plans.

The design used the same v2 codec for Terraform state, saved binary plans
with their lockfile presence preserved, and plan text. The scope was derived
from immutable organisation, environment, project and binding UUIDs, not names.
Forest, the converter and offline recovery needed to agree on the bytes even
without a running Forest server.

## Why nested keys

Each body gets a fresh AES-256-GCM data key. The scope KMS key wraps that data key; an independently controlled class key wraps the resulting KMS ciphertext. Two parallel wraps would let either authority open the body on its own. Authenticated data binds the body to its scope, purpose, record and length, and binds the outer wrap to the exact KMS ARN and class key version. A trusted object reference pins the sealed bytes. A checksum is not an authenticated reference if the caller takes it from the same untrusted object.

## Rotation and failure

KMS rotates its material every 90 days without changing the ARN or touching an object. A new class key version every 30 days needs an outer rewrap, not a KMS call. A replacement KMS ARN needs an inner rewrap. Neither changes the body nonce or ciphertext. Retain the old keys and exact versions until dependent exports and backups no longer need them and recovery has been rehearsed. Storage, not the codec, publishes a new immutable blob revision and fences outdated writers.

An unavailable key, mismatched binding or ARN, or corrupt ciphertext blocks the read; there is no plaintext or org-secret fallback. The caller must supply a trusted scope policy and an already loaded class key ring. Only the offline recovery caller may select an approved related KMS replica; the original ARN stays bound to the object. This defends against data-only disclosure, not a compromised runtime or misuse of authorized access.

## Key material in memory and logs

The codec keeps every DEK, KEK and derived key in buffers wiped on drop, and wipes the AES-GCM state itself: `aes-gcm` 0.10 wipes its round keys, but POLYVAL's runtime CPU detection never drops the hash key and accumulator.

The AWS adapter keeps the plaintext DEK out of SDK-owned buffers and traces in both directions:

- **Encrypt.** The SDK serializes an all-zero stand-in. Before signing, the adapter writes the real base64 DEK into a request body it owns, and sends it as an opaque body so Smithy's request traces show no bytes.
- **Decrypt.** The adapter collects the response into a buffer it owns and hands it on as the only frame, so Smithy's buffering reuses it instead of copying. The SDK decodes the DEK into one allocation that the adapter takes over and wipes.
- **Tracing.** SDK polls also run under a no-op subscriber, which covers `LOG_SENSITIVE_BODIES=true`, `LOG_SIGNABLE_BODY=true` (SigV4 prints the signed body, which then holds the real key) and service error text. Retries are off, so no replayable copy is kept between attempts.

Tests capture TRACE output with a synthetic canary, check the signed body still carries the real key, and count owned key buffers back to zero after success, a service error, and cancellation of an encrypt in flight and of a decrypt mid-response.

What stays outside the wipe: hyper's read and write buffers, rustls plaintext records, SigV4 payload hashing on the stack, and incoming network chunks hyper still shares. These are ordinary allocations in the HTTP/TLS stack that no AWS SDK transport exposes. Callers must not attach an interceptor or transport of their own that logs KMS messages.

This residual is accepted for v2 (build lead, 2026-12-15). Reaching it needs read access to the live Forest process's memory, and the boundary above already excludes a compromised runtime. A zeroizing HTTP/TLS transport is later hardening, not a v2 gate. Core dumps and debug bundles stay disabled for the state service.

## Deployment boundary

The library does not wire server or storage paths, migrate or activate a scope, provision keys, or change [org-secret bytes](/decisions/org-secret-store.md). Synthetic interoperability vectors are not evidence of live KMS, key retention, or recoverability; those require the dev gate.
