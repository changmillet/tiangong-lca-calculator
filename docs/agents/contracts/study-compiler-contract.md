---
title: Study Explicit Model Compiler Contract
docType: contract
scope: repo
status: active
authoritative: true
owner: worker
language: en
whenToUse:
  - when preparing or executing the bounded Study explicit-connection profile
  - when implementing the owned W06 source, artifact or job adapter
whenToUpdate:
  - when Study source, normalized model, input or result schemas change
  - when compiler identities, numerical rules, bounds or qualification evidence change
checkPaths:
  - crates/solver-core/src/service.rs
  - crates/solver-worker/src/study/**
  - crates/solver-worker/src/bin/study_compile.rs
  - crates/solver-worker/src/bin/model_calculate.rs
  - docs/agents/contracts/study-compiler-contract.md
lastReviewedAt: 2026-12-31
lastReviewedCommit: f8a188d2fd7fef0e986113c7e545c0e62d8e3ec1
lastReviewedNote: "Worker #460. Extended local StudyResult methodMappingEvidence with optional additive notApplicableCanonicalFlowCount, unmappedForeignFlowCount, and unmappedForeignFlows derived strictly from complete verified static LCIA bundle catalogs (canonicalCatalogVerified + canonicalCatalogColumns on local PreparedInput only), failing closed on partial bundles and preserving legacy MethodMappingEvidence round-trip and hosted byte compatibility."
related:
  - study-p0-calculation-profile.md
  - ../repo-validation.md
  - ../../lca-api-contract.md
---

# Study explicit compiler

`study::prepare` and `study::execute` implement the bounded local numerical
producer for `lca.study-explicit-v1`, compiler `study.compiler.v1`. They do not
register jobs, activate an API, attest source authorization, or declare a
business/scientific qualification. P0 remains offline and unchanged. W06 must
qualify the runtime adapter before enabling a hosted profile.

## Formats and trusted source boundary

`crates/solver-worker/src/study/contracts.rs` owns strict camelCase DTOs:
`lca.study-source.v1`, `lca.study-normalized-model.v1`,
`lca.study-prepared-input.v1`, and `lca.study-result.v1`. Unknown DTO fields fail;
raw TIDAS source documents preserve their broader source schema.

A SourceInput contains the exact origin LifecycleModel reference, raw UTF-8 JSON
strings and byte hashes of LifecycleModel/Process/Flow/FlowProperty/UnitGroup
revisions, ordered methodRefs, declared cutoffs, amount overrides and optional
frozen StudyBinding. Embedded source UUID/version must match the descriptor.
The compiler parses the actual TIDAS processInstance graph and exchanges; it does
not accept preassembled A/B/C as a source model. Connection Flow versions must
be explicit. When a Flow selects multiple same-direction exchanges, the model
must specify `@exchangeId`; no ambiguous first-match fallback is used. Without
selectors, connection discovery chooses Output on the supplier and Input on the
consumer. Treatment inputs or other signed ports require explicit selectors;
`outputExchange` is a connection field name, not a positive-coefficient rule.

Source documents also carry server-resolved `stateCode` and `ownerActorId`, with
an optional SourceInput `actorId`. The compiler rejects reserved/public Result
states including 120, and accepts only public 100 or draft 0 whose owner equals
the stated actor. **These asserted JSON fields are not authorization receipts.**
Only W06's independently authorized resolver may supply them at runtime: it
must read actual DB rows, enforce actor/source scope, and immutably bind exact
state/owner observations and origin/artifact identity under the acquisition/job
authority. Caller-controlled compiler JSON cannot bypass that producer. Public
prepared artifacts retain state codes but omit actor/owner IDs and raw documents.

The existing async TIDAS export adapter and original source export artifact
identity require separate qualification. SourceInput's `sourceHash` is SHA-256
of its exact bundle bytes; it is not automatically the original exporter ZIP's
byte hash. W06 must bind original source snapshot -> verified dependency bundle
-> prepared output through owned-task readback/completion. A newly authored
single-instance test LifecycleModel does not prove that an existing dataset
LifecycleModel was resolved. Actual production authoring needs its own authorized
versioned issuer; an arbitrary test origin UUID is never such an issuer.

## Numerical rules

Each activity axis is `(instanceId, pivotExchangeId)`, including same-source
instances. Each instance retains its declared reference view; every explicitly
supplied product adds its own view. These are allocated product-system activity
views, not ordinary snapshot Process columns. Matrix rules build `(I-A)x=y`,
`g=Bx`, `h=Cg` without cutting cycles or propagating one-pass multipliers. Study opts into the
additive core `with_exact_zero_policy` constructor, which prunes only exact zero
and enforces the retained-cache capacity. Existing core constructors keep their
historical 1e-15 threshold. Tiny finite coefficients can have material amplified
impacts and must not silently disappear. The Study compiler/profile continues to bind this policy. Ordinary Worker
solves also select exact-zero storage as of solver semantics v3. Study arithmetic
is unchanged. A prepared input binds the shared calculation fingerprint and
must be regenerated when that identity changes.

The shared calculation reference now includes `json_number_policy = binary64-roundtrip.v1`. Regenerate prepared inputs for the current calculation identity. Study retains its own lexical number handling, duplicate-key checks and input limits. Never rewrite a historical Run or its attached evidence to match the new fingerprint.

The existing allocation resolver validates declarations and fractions. A view's
pivot never receives allocation. Explicit/sparse zero remain zero. Undeclared
burden belongs to the original reference view; a non-reference targeted product
view receives zero undeclared burden. Independent non-reference products without
valid allocation are rejected. Source inventory is never rewritten or
materialized twice. Companion product views are independent allocated systems;
this profile does not assert physical co-production or expand implicit suppliers.

A signed reference normalizes by absolute amount, retaining an Input/treatment
negative pivot. Input contributes minus its amount; Output contributes its amount.
Connected nonzero supply and consumption must have opposite signed coefficients
and exact Flow/unit identity. Same direction labels can balance when amount signs
differ; opposite direction labels alone do not guarantee eligibility. Zero demand
has no sign requirement; reference pivots remain finite and nonzero. A
`study_connection_direction_mismatch` names the shared Flow/version and both
instances, exchanges, directions, amounts and signed coefficients. Numeric fields
use scientific notation; consumers expose only bounded recognized diagnostics.
Neither the check nor its recovery changes input signs. Multiple providers per consumer port
are unsupported. Every nonzero unconnected non-reference technosphere exchange
requires an explicit located cutoff or declared supply boundary. Cutoff reasons
remain frozen evidence; no provider inference is performed.

Allocation/normalization evaluates amount times share divided by the absolute
pivot using binary mantissa/exponent decomposition. Intermediate underflow or
overflow must not erase a representable normalized value. A final nonzero value
below the smallest f64 subnormal, or above finite f64, is rejected explicitly.
Opposite-sign connection checks compare nonzero signs directly, never a product
whose magnitude could underflow or overflow.

Unit handling supports only exact reference FlowProperty/UnitGroup chains whose
reference factors are exactly one. Incompatible versions, missing support,
non-reference conversions or label-based conversions fail. Elementary B uses
gross source amounts, preserving explicit negatives; direction is retained on
the inventory axis for factor selection. Only the existing verified static bundle
and `lcia_nonregional::prepare_static_method` may issue production factors.
Missing exact method/Flow/version/direction coverage stays in the explicit gap
list; an actual numeric-zero factor is matched coverage. For local
`lca.model-local.v1` runs only, when an unmodified complete verified static LCIA
bundle (`has_complete_method_catalog()`) is loaded, `PreparedInput` records
`canonicalCatalogVerified: true` and `canonicalCatalogColumns` (inventory axes
whose exact `(flowId, flowVersion, direction)` exists across the verified static
LCIA bundle; `canonicalCatalogColumns` is omitted when empty, including verified
catalogs with zero matching inventory axes). Local `StudyResult.methodMappingEvidence`
then emits optional `notApplicableCanonicalFlowCount` (canonical flows without a
factor in this specific method) plus `unmappedForeignFlowCount` /
`unmappedForeignFlows` (flows absent from the verified static catalog). Intentionally
partial static bundles and unverified inputs fail closed by omitting those
optional split fields, while previously verified complete bundles whose contents
or method metadata/order are mutated after verification are rejected
(`study_static_bundle_tampered`). Local execution requires either in-memory
compiler attestation or revalidation against trusted `VerifiedMethods` via
`local::execute_with_methods` (which verifies selected methods, factors,
unmatched columns, unique inventory axes, and catalog state, and when
`canonicalCatalogVerified` is `true`, every column matched by a selected method
must appear in `canonicalCatalogColumns`). Legacy `MethodMappingEvidence`
artifacts round-trip without inventing contradictory zero defaults, and both
serialization and deserialization enforce the split invariants (all-or-none
optional split, explicit JSON `null` rejected, unique `(flowId, flowVersion,
direction)` identities, finite nonzero amounts, and exact bitwise amount match
for every foreign flow in `unmatchedFlows`). Hosted `lca.study-explicit-v1`
`PreparedInput` rejects all local-only keys (`unmatchedFactorColumns`,
`canonicalCatalogVerified`, `canonicalCatalogColumns`) even when `false`, `[]`,
or `null`, keeping hosted `PreparedInput` and hosted `StudyResult` strictly
byte-compatible.

Overrides are unique finite replacements at
`/instances/<ASCII-id>/exchanges/<ASCII-id>/amount`. Source quantitative-reference
amount overrides, provider changes, parameters, arbitrary JSON paths and other
conversions are rejected. Overrides are sorted and retained even when a change
has the same numeric value as its source. Changing a Scenario requires a fresh
preparation. Functional unit amount is finite, positive and at most 1e12, with
exact reference Flow/unit; ordered methods equal the frozen definition's refs.
Base preparation has no StudyBinding/inputHash and uses unit reference demand.

## Identities and replay

W08 [analysis](study-analysis-contract.md) reuses frozen P1 prepared/result
bytes and execution validation. Its facts-only numeric strings and new config
domain do not change any encoding, semantic hash or calculation rule below.
No live model/factor reload is performed by the analysis path.

Legacy `calculation_contract::descriptor/fingerprint` and global cache/snapshot
semantics are unchanged. Study identities explicitly bind compiler/profile plus
the existing opaque core calculation reference. An extension of the global
calculation descriptor requires its own deliberate compatibility/rebuild review.

Semantic encoding uses UTF-8 compact JSON with lexicographically sorted object
keys, preserved schema-defined array order, literal Unicode, no final newline,
and pinned serde_json shortest-roundtrip finite f64 encoding. Effective amounts
and matrix signed zero normalize to positive zero. Document arrays, instances,
exchanges, ports, cutoffs and overrides sort by their identity/path; method order
is semantic. Raw source document byte hashes remain exact and therefore change
if the original document bytes change, even for a metadata-only change.

The SHA-256 input is `<domain UTF-8> + NUL + <encoded JSON>`. `study.model.v1`
binds model, matrix/axis/demand, coverage, method-source hash, compiler/profile
and calculation reference, and for local `lca.model-local.v1` inputs conditionally
includes `unmatchedFactorColumns` when non-empty, `canonicalCatalogVerified`
when `true`, and `canonicalCatalogColumns` when non-empty (all omitted on hosted
`lca.study-explicit-v1` inputs). `study.input.v1` additionally binds frozen
StudyBinding and modelHash. SourceHash and artifact hashes are exact-byte domains,
without this prefix; none can substitute for model/input/calculation identity.
The independent fixed golden encoding test guards domain separation.

Prepared input persists the full frozen normalized graph and numerical input.
`decode_prepared` verifies exact artifact bytes, schema, current calculation
reference and semantic identities. Replay never queries latest source data.
Identity validation alone does not prove issuance: W06 must bind the typed
artifact to the current owned preparation and its fenced completion.

## Bounds and lifecycle

Default hard maxima: 4 MiB source, 512 documents, 64 instances, 128 views,
4096 exchanges, 25 methods, 32768 matrix nonzeros, 131072 dense cells, 4 MiB
prepared artifact, 256 MiB estimated owned compiler/matrix allocation and 30s
phase budget. Smaller limits are supported; requests cannot raise the ceiling.
Allocation admission estimates source bytes times eight, expanded per-instance
Process JSON bytes times 32 (including allocation metadata and normalization/hash
staging), plus dense cells times 64. A streaming counting writer preflights the
aggregate expanded Process bytes against the artifact ceiling and owned-memory
budget **before any per-instance inventory/allocation cloning**. The matrix
admission includes that retained normalized estimate rather than checking the
stages as separate independent budgets. These conservative estimates are in
addition to source/count/cell/NNZ caps. This estimate is not an RSS claim
for native libraries or the separately verified static-bundle loader. W06 must
apply the process/total RSS, download, upload, concurrency and temp-space bounds.
The initial API/DB artifact transfer ceiling is the same 4 MiB. A larger original
export or compiled artifact is rejected or remains unavailable until a separately
qualified bounded transfer protocol exists; it is never truncated.

Native execution checks finite x/g/h and strictly nonnegative activity (tiny
negative values are rejected rather than clamped because high inventory/factor
intensities can amplify them),
and `(I-A)x-y` max residual `<=1e-12*scale`, `scale=max(1,|x|,|y|)`. Singular,
negative, oversized, nonfinite and excessive-residual outcomes fail; no solver
fallback is used. Time checks occur at phase completion. W06 must run synchronous
native work in a killable subprocess; a Tokio timeout cannot terminate UMFPACK.
Periodic lease renewal, cancellation, retries, storage upload and atomic
service-only completion are W06 responsibilities, not pure compiler test proof.

## Qualification evidence

The source-model tests exercise core solves for cycles/self-reuse, allocation,
independent nonzero repeated-instance demands, signed treatment references,
zero/negative amounts, exact identities, unit conflicts, unsupported overrides,
coverage, artifact integrity and hash stability. The 64-instance/128-view
native envelope test produced a roughly 167 KiB prepared input and solved in
19ms on the task's Apple Silicon local environment, max residual about 5.3e-23.
This is a bounded local observation, not cross-platform capacity qualification.

The task's private-source cement execution uses the exact public Process
01.01.000, nine Flows and four numeric support documents, plus a **task-authored**
single-instance LifecycleModel and explicit four upstream cutoffs. The verified
pinned method/default loader supplies factors. Actual source->compiler->core
execution at 1000kg yields h=[1092.8,1.796202], four inventory axes, five coverage
gaps and zero balance residual. P0 supplies independent expected subtotals only.
The model explicitly carries TASK_AUTHORED_TEST_MODEL alongside the source scale,
workflow, particle, units and coverage findings. It proves bounded compiler
execution from real inventory, not a real hosted source acquisition, authorized
published LifecycleModel, full LCA, scientific review or business acceptance.
Raw acquisition documents and account/identity wrappers remain outside Git. Full offline CLI execution including the verified static-loader phase measured
28.58s wall / 21.74s user and 111820800 bytes maximum resident set size on
Rust/Cargo 1.99.1 arm64; native execution itself was 2ms. The 30s compiler/native
phase checks exclude static preload. W06 must bound and heartbeat preload as well
as enforce total job/process time and RSS, rather than infer a whole-job timeout
from that phase setting.


## Calculation reference extension boundary

This delivery binds the existing `{kind:"calculation_contract",schema:
"lca.calculation-contract.v1",sha256}` unchanged, plus profile/compiler identity
inside both Study hashes. If a separately transported numerical descriptor is
needed, the proposed additive descriptor is `lca.study-calculation-contract.v1`
with exact fields `profileId`, `compilerVersion`, `matrixZeroPolicy:"exact-zero-v1"`,
`allocationSemantics:"tidas-reference-allocation-v5"`,
`linkingSemantics:"signed-flow-balance-v1"`,
`lciaSelection:"lcia.nonregional-source-defaults.v1"`, `coreCalculationContractRef`.
Its distinct reference would have `kind:"study_calculation_contract"`, that
schema and a Worker-issued SHA-256 of the exact versioned descriptor bytes.
This is a proposed transport extension, not an issued additional reference or
permission for consumers to synthesize one. Admitting it requires coordinated
API/Database version qualification; the current typed core reference cannot be
relabeled, globally replaced or silently recanonicalized.


The owned runtime is specified separately in [study-runtime-contract.md](study-runtime-contract.md). Study artifact/source/IPC decoding uses the bounded exact-f64 codec in `study/json.rs`; ordinary serde_json float parsing is not changed. Decimal normalized matrices and nested allocation numbers must retain original f64 bits across serialization, decoding and semantic rehash, as well as pass integer-only fixtures.

## Independent local Model input

`study::local` and `model_calculate` provide the local `lca.model-local.v1`
profile. The editable `lca.model-input.v1` document contains `model`, canonical
supporting `datasets`, optional complete `backgrounds`, exact `methods`, positive
functional `amount` (default 1), explicit `cutoffs` and optional `limits`. It
contains no actor, server state, StudyBinding or caller-maintained hashes. This
local profile is not accepted by hosted Study execution or its prepared replay
contract; it grants no server authorization or publication authority.

The resolver supplies only Model-declared Process instances and numerical
Flow/FlowProperty/UnitGroup dependencies. Each selected background is the complete
Process `get-result --kind lci` artifact, with source Process identity, result
identity, reference quantity/unit and all signed elementary rows. Local execution
does not consult live publication state. The aggregate replaces the original
Process exchanges; it is scaled against its published reference quantity and is
never expanded or allocated a second time. Duplicate/mismatched/incomplete
backgrounds, unused backgrounds, ambiguous connections and conflicting units on
a shared inventory axis fail explicitly. Source metadata does not link providers.
Before assigning a source reference exchange ID to the published background port,
normalization requires exactly one source exchange at that ID with the same Flow
ID/version and direction. A mismatch reports the instance, reference and expected
versus actual identities. Original source amounts need not equal the published LCI
pivot: the latter remains the normalization basis. Background units remain the
published units; existing connection and inventory-axis checks reject conflicting
unit/property identities without requiring the background's original upstream closure.

An ordinary local Process can consume background Flow B and supply foreground
Flow A with an explicit ratio. Additional physical burdens are ordinary exchanges;
a zero-direct-burden proxy still carries its upstream inventory. Every edge retains
exact port identity/unit checks. The engine does not infer equivalence or approve
proxy assumptions, and no new Process type or solver mode is introduced.

Location/function group rows use the existing nonregional Flow/version/direction
axes; provenance remains in the Run's original input.

A complete empty local inventory yields empty public inventory axes and zero
impacts after the explicit activity system is solved. The sparse backend's
positive-dimension requirement uses one private all-zero row in this case; it
never creates a public Flow or masks missing inventory. Hosted Study retains its
existing empty-axis admission rule. For this local profile, an absent factor in the complete verified method is a normal sparse method definition: the Flow makes no contribution to that method. It produces no coverage warning and does not make `completeLciaScores` false, while local `StudyResult` emits additive `methodMappingEvidence` per method distinguishing nonzero elementary flows with non-zero characterization factors (`characterizedFlowCount`), explicit `0.0` factors (`explicitZeroFlowCount`), and absent factors (`unmatchedFlowCount` plus deterministically sorted `unmatchedFlows`). Missing or corrupted method data still fails verification. Historical hosted Study coverage artifacts retain their recorded protocol semantics and omit `methodMappingEvidence`.

The local executable reads an explicitly provided factor directory with the
existing verified static loader, then invokes the shared compiler/core. No DB,
queue, credentials, automatic provider selection, download or retry is required.
`--describe` reports the input profile and resource defaults without loading data; `--check --static-cache <directory>` verifies the complete method cache and reports readiness without calculating or writing a Run; `--preflight --input <file> --static-cache <directory>` validates, compiles, and verifies solvability of a local model without creating a Run directory, returning structured dimensions, balance residual, per-method unmatched elementary-flow visibility, and explicit `blocked` diagnostics when invalid. The binary also exposes local sparse UPR library and local foreground uncertainty modes (`capabilities.librarySparse = true`, `capabilities.analyzeLocal = true`), all strictly mutually exclusive with one another and with single/batch calculation modes:

- `--library-compile --input <spec-or-dir> --output-dir <compiled-dir>` (`study::library_sparse`) compiles either a `lca.library-upr.v1` JSON file or a TIDAS package directory (`processes/`, `flows/`, `flowproperties/`, `unitgroups/`) strictly in sparse `O(N + nnz)` memory without dense `n^2`/`mn`/`km` allocation. Provider linking separates standard explicit `defaultProvider` / non-trace dataset numbers (requiring exact `(flowId, flowVersion)`, opposite signed coefficient, and unit/unit-identity match), EcoSpold1 `tidasimport:sourceTrace` links (requiring unit/unit-identity match plus either matching flow ID or matching normalized product name while permitting EcoSpold1 credit/waste signs), and implicit unique `(flowId, flowVersion, oppositeDirection)` fallback (requiring opposite signed coefficient and unit/unit-identity match). It validates UMFPACK factorizability under `SolverService::with_exact_zero_policy` before atomically publishing `matrix.bin` (`TGLIBM01` little-endian binary header plus normalized `A` and `B` triplets retaining signed treatment semantics), `axes.json` (`lca.library-sparse-axes.v1` with `matrix.bin` SHA-256), and `manifest.json` (`lca.library-sparse-manifest.v1`).
- `--library-export-lci --library-dir <compiled-dir> --process-id <id> --output <lci.json> [--static-cache <directory>]` verifies `matrix.bin` SHA-256 against `axes.json`/`manifest.json`, prepares UMFPACK factorization, solves `(I - A) x = e_i` and `g = B x` with finite non-negative balance residual `<= 1e-10 * scale`, and writes a complete `schemaVersion: 1, kind: "lci", complete: true` artifact directly consumable in `local::ModelInput.backgrounds`. When `--static-cache` is supplied, stdout also reports verified sparse LCIA scores and explicit `unmatchedFlowCount`.
- `--analyze-local --input <file> --static-cache <directory> [--output <file>]` (`study::local_analysis`) executes local foreground OAT tornado sensitivity and multi-distribution Monte Carlo (`lca.model-local-analysis.v1` -> `lca.model-local-analysis-result.v1`) over a shared acyclic variable DAG (`Fixed`, `Uniform`, `Triangular` using dimensionless scaled inverse CDF to avoid large-magnitude overflow, `Normal` failing closed with `analysis_bounded_normal_rejection_exhausted` rather than clamping on rejection exhaustion, `LogNormal` with deterministic `sigma = 0` point mass, `BetaPert`, `DiscreteEmpirical`, and `Derived` arithmetic expressions) reusing the SP800-90A `HMAC_DRBG-SHA256` generator from `study::analysis_advanced::rng`. Scenarios prepare once via `local::prepare` and mutate in memory without per-draw JSON re-serialization; paired scenarios evaluate under Common Random Numbers (CRN) to report max-abs scaled Welford `mean`/`sd`/`mcse` (failing closed with `analysis_nonfinite_statistic` on any non-finite output), Hyndman-Fan type-7 quantiles (`p2_5`, `p5`, `p50`, `p95`, `p97_5`), exact midrank Spearman rank correlations, and paired `probCompareLessThanBase`.

Hosted Study formats, hashes, bounds, and admission rules remain unchanged. The binary builds in `solver-worker` as a thin entrypoint. The local package producer
`scripts/package_model_runtime.py` bundles a target-native executable, its relocated
native dependency closure and verified method assets for CLI installation on
macOS ARM64, Linux glibc x64/ARM64 and Windows x64. Windows uses
`bin/model_calculate.exe`; Unix uses `bin/model_calculate`. The input, Run and
scientific contracts are identical across targets; native qualification is required
separately for each platform. This
package does not activate hosted execution.

Local `limits` fields are `maxInputBytes`, `maxDocuments`, `maxInstances`,
`maxViews`, `maxExchanges`, `maxDenseCells`, `maxArtifactBytes`, `maxMemoryBytes`
and `timeoutMs`. Defaults are respectively 4194304, 512, 64, 128, 4096, 131072,
4194304, 268435456 and 30000. Positive values may exceed the hosted Study ceilings;
size budgets must fit the target's signed pointer integer and timeout fits u64.
Checked matrix dimensions, safe allocations and scientific rules still apply.
The local nonzero budget follows `maxDenseCells`; at most 25 methods and functional
amount at most 1e12 remain supported. Unsupported fields fail rather than being
silently ignored. Memory estimates exclude static-loader/native-library RSS;
phase time checks are not a process termination mechanism. The caller must bound
and reap the complete child process, including factor preload.

`--input`, `--static-cache` and `--output-dir` are explicit binary arguments.
`--max-input-bytes` bounds initial file acquisition (default 4194304); the CLI
passes the prepared input's selected budget. The output directory must be new.
Only after numerical success are input, prepared matrices/axes, result and compact
summary published as `input.json`, `prepared.json`, `result.json`, `summary.json`.
The input is the actual bytes consumed, the summary records the engine package
version and result completeness, and internal prepared identities are generated
automatically. Failed publication can leave an incomplete owned directory; retain
it for diagnosis and use a new directory for a new calculation. Existing results
are never overwritten or invalidated by later online changes.
