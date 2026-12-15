---
type: Decision
title: Inspect native OpenTofu roots outside release staging
description: Local preparation selects committed Terraform source without component hooks and keeps it out of the upload directory.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest/src/cli/release/prepare/native.rs
tags: [decision, terraform, cli]
status: draft
generated: { by: claude-code/gpt-6.3-astra, at: 2026-12-14T20:53:00Z }
---

An existing root should not need a component that re-emits every file as a template. Each environment can name `config.terraform.root` as `.` with a distinct exact Terraform destination. Shared projects require explicit selection of one environment. The local CLI reads regular Git blobs at a full commit ID, preserves module-relative paths and the [provider lock](/decisions/terraform-lock-files.md), and records the source inventory alongside the deployment tree. Its adoption mode allows an external, separately hashed CUE file and HTTP override instead of the recovery backend, never a working-tree overlay of arbitrary files.

Shell scripts can be both executable files in a checkout and text inputs to `file()` or `templatefile()`. Select them only by exact, reviewed include paths and stage the bytes without execute permissions. Automatically including all scripts would also collect unrelated operational tooling; inferring which paths an expression evaluates to would require evaluating project code.

A nested backend may be an independent root or a mistake in a required module. Do not guess from its contents. The environment can exclude an explicit directory subtree before reading its blobs. Reject conflicting includes and retain the child-backend error elsewhere. The operator reviews the omitted paths in the manifest and validates the resulting tree separately.

This is local preparation, not release admission. An existing release can run triggers. Keeping this tree outside `.forest/deployment` prevents a later annotation from automatically picking it up; ordinary preparation must not silently publish an empty configuration for the same project. A source digest cannot establish repository identity, ownership of the state or permission to run providers. Hosted runs need independent verification and a scoped, isolated job before the source can enter a release path.
