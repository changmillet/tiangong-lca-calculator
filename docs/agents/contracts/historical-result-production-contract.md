---
title: Historical result producer contract
docType: contract
scope: repo
status: active
authoritative: true
owner: worker
language: en
whenToUse:
  - when generating explicitly admitted historical LCIA correction candidates
  - when binding original method material and frozen numerical operators
whenToUpdate:
  - when historical input admission, artifact generation or execution identity changes
checkPaths:
  - crates/solver-worker/src/historical_correction.rs
  - crates/solver-worker/src/historical_correction/**
  - crates/solver-worker/src/bin/historical_result_producer.rs
  - crates/solver-worker/src/calculation_bundle.rs
lastReviewedAt: 2026-12-27
lastReviewedCommit: d278f4dd53ad596aaf5a15f8b4ff26415edbc3b5
lastReviewedNote: "Worker #447. Reconstructed evidence preserves the archived scope and method source without auxiliary gap files."
related:
  - ../../../AGENTS.md
  - ../../../docs/lca-api-contract.md
  - ../repo-validation.md
  - ../repo-architecture.md
---

The `historical_result_producer` binary generates a bounded local batch from an authenticated coordinator's admitted plan. It preserves the original technosphere operator, exact process and method positions, original demand and original method versions. It reconstructs direction-specific biosphere rows and selects a unique nonregional default from the original method documents. Only matching factors contribute to each method. Ambiguous source defaults, source substitutions and inconsistent identities fail before publication.

The binary performs no database, queue, network or upload operation and loads no service credentials. The coordinator owns source rights, Worldsteel and inseparable-source exclusion, actual original-record admission, production identity allocation and the operational audit record. The plan's integrity hashes do not constitute approval. Unknown authority fields such as a human approval string are rejected.

## Input plan

Use `--plan`, `--plan-sha256`, `--input-root`, `--output` and `--approved-object-base`. The schema is `lca.historical-result-generation.v1`. The plan contains an operation ID, an admitted scope-receipt digest, the complete admitted original-record tag inventory, an HTTPS object endpoint ending exactly in `/storage/v1/s3`, an explicit bucket and canonical prefix, and the snapshots to generate.

Each snapshot supplies an independently allocated new snapshot UUID and byte-bound relative references for its original snapshot HDF5, original index, original release sidecar, original source closure and original request export. Each record supplies original and replacement job, worker-job and result UUIDs and its original result artifact reference. Request exports retain the original `record_tag`, `request` and `original_result_sha256` fields. Raw old result, snapshot, sidecar, document and query identities are verified against the admitted bytes. New identities must be unique and differ from their corresponding originals.

The original request export must include a `scope_receipt` with `scope` equal to `verified_input_scope` and `protected` equal to `false`. Its `snapshot_tag`, `matrix_sha256`, `index_sha256` and `source_sha256` must match the planned source tag and the corresponding original file digests. The coordinator independently checks the authorization and provenance of the export. The historical reader accepts only self-contained HDF5 datasets with the expected types, dimensions and size limits.

The historical source closure is decoded from the admitted compressed object. The existing original-document validation covers every frozen document. Selected method factors match exact Flow UUID, Flow version and exchange direction. The primitive projection neither chooses providers nor reinterprets substances, regions or scientific suitability.

Versioned snapshots require separately bound reconstructed calculation evidence. The schema version, `scope_manifest_sha256` and `lcia_method_factor_source` must exactly match the admitted original index. The reader ignores obsolete pair counts in archived evidence. After verifying the exact plan bytes, it discards the optional legacy `coverage_gaps` reference on each snapshot. Other unknown plan fields are rejected. The producer neither reads nor emits a gap file. Legacy snapshots retain absent versioned evidence. An archived static source remains its actual original version. Database-method records acquire no fabricated static version.

All-unit records additionally supply the exact original query and canonical bundle manifest. The historical bundle finalizer accepts a method set only after both original byte digests, snapshot identity, manifest reference and method count have been verified. Ordinary `CalculationBundleWriter::finish` retains the currently pinned method material. The explicit historical finalizer carries the actual original method set.

## Generation and output

Only original numerical payloads are replayed. New source selection, provider discovery, new allocation policy, current numerical-eligibility marking and global snapshot selection are outside this path. Historical configuration is retained with a separate historical fingerprint and actual source-default policy. The compiled current DEFAULTS material is absent from the snapshot's `lcia_defaults_sha256` because it was not consumed.

The producer uses the owned exact-zero solver and native snapshot/result/bundle codecs. It emits immutable local artifacts, complete ordered method/process axes, a separate direction-aware biosphere axis, bound source/release artifacts and actual result bytes. All-unit output includes the canonical bundle, query index and compact HDF5 descriptor. Semantic downloads remain on the existing on-demand query/export path.

Each file receipt records its exact digest, size, role, relative local path, object key and planned HTTPS URL. Keys follow the existing `snapshots/<snapshot>/snapshot/...`, `snapshots/<snapshot>/jobs/<job>/...` and global `calculation-bundles/<job>/<content-hash>/...` namespaces. The caller's approved object base must match exactly. Local transport URLs and credential-bearing URLs are not production inputs.

The final receipt appears only after all planned records have completed. Its state is `generated-awaiting-upload-and-registration`, with `registered=false` and `uploaded=false`. Partial files remain private after failure, with a bounded private failure record. Existing output directories and files are never overwritten. Upload acknowledgment, rights recheck, retention, cache/query/download validation and actual result correction remain separate coordinator operations. The existing `result_artifact_builder` can derive local query artifacts and use its reviewed transport path after admission.

## Executable identity and target

The historical descriptor binds the actual executable SHA-256, owned Rust producer/projection/source-binding slices, exact plan bytes, base Worker descriptor and rules. It declares frozen historical input semantics. It cannot be supplied a caller-selected fingerprint and does not mutate the ordinary Worker contract or active snapshot state.

Production generation requires a real Linux x86_64 executable. Qualify it against the actual target ABI and SuiteSparse/HDF5 runtime from the owning build pipeline, with locked dependencies, corresponding source, reviewed commit and binary provenance. The initial production target was independently observed as Linux x86_64 with glibc 2.39. That observation requires execution-time revalidation.

`--offline-verification` executes the same provenance, identity, path, method and numerical rules on a local qualification target. Its descriptor and receipt explicitly set `productionIdentityEligible=false` and its execution stage changes the fingerprint. Such an artifact cannot qualify production activation. `--validate-only` checks plan structure and binding only and explicitly reports `dataArtifactsVerified=false`.

The producer does not register or activate any contract. Approved operation-specific storage/database mechanisms must keep unrelated ordinary jobs, caches and snapshot selection unchanged. The global active-contract singleton is not implicitly switched by this binary.

## Verification

Run the historical module tests, the native single/all-unit CLI qualification on admitted private copies, the ordinary bundle regression tests, `make check`, all-target/all-feature Clippy and the formatting check. Positive CLI qualification must verify actual HDF5 and bundle readback, bytes, identities, complete axes, source/default material and numerical equivalence. Negative controls cover changed source hashes, unadmitted or duplicate records, reused identities, ambiguous defaults, wrong method versions, path traversal, malformed endpoint/bucket/prefix and existing output replacement.

Use only synthetic data in tracked tests. Actual admitted source bytes and result values remain private. The local qualification report must distinguish synthetic checks, actual admitted inputs, the production target and completed publication effects.
