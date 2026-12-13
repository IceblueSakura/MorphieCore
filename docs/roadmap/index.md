# Development Roadmap

This page owns active scope, planned execution order, pending decisions, deferred work, explicit non-goals (`Not planned`), and release/integration gates. Known qualification gaps and limitations live in [Unscheduled issues](unscheduled-issues.md).

[Architecture](../architecture/index.md) owns accepted design, [API expansion design](../proposals/index.md) owns unselected proposals, and [Development](../development.md) owns shared testing conventions and overall acceptance status. Completed slices are removed; Git preserves history.

## Contents

- [Current status](#current-status)
- [Planned order](#planned-order)
  - [Consolidation queue](#consolidation-queue)
  - [Incremental architecture and verification](#incremental-architecture-and-verification)
  - [Stage 4 pending scope](#stage-4-pending-scope)
  - [Stage 5 backlog](#stage-5-backlog)
- [Pending decisions](#pending-decisions)
- [Deferred work](#deferred-work)
  - [Deferred Generation semantics](#deferred-generation-semantics)
  - [Deferred acceptance](#deferred-acceptance)
  - [Only if needed](#only-if-needed)
- [Not planned](#not-planned)
- [Integration handoff](#integration-handoff)
  - [Partial-delivery exit](#partial-delivery-exit)
  - [Public route activation review](#public-route-activation-review)

## Current status

- **Stateful API freeze:** Upstream and downstream stateful APIs (`store: true`, reference-based continuation, stored-resource operations) remain [experimental and disabled](../architecture/history-and-replay.md#stateful-history). Exclude their acceptance from model adaptation and issue repairs until explicitly enabled by the user.
- **Delivered Stage 4 slices:** Independent Embeddings, Static Images Generate & Edit, Audio Speech and Transcription, selected Decision profiles, [text-to-video](../usage/api-reference.md#video-generation), and [vision files for image edit](../usage/api-reference.md#vision-files) are implemented.
- **Pending Stage 4 & Stage 3 items:** Decision extensions, Files & Uploads, media extensions, conditional Stage-3 tool follow-ups, [unscheduled issues](unscheduled-issues.md#unscheduled-issues), R09 real-account failover, and opt-in Agent session files advance independently as scheduled.

## Planned order

**Consolidate before expanding.** First close gaps in shipped workflows, then simplify the rules and context needed to maintain them. The stages below remain the expansion backlog, not concurrent work. Revisit exploration after the [consolidation queue](#consolidation-queue) exits.

| Stage | Goal | Exit evidence |
|---|---|---|
| **3 — Conditional compatibility follow-ups** | [Conditional packages](unscheduled-issues.md#conditional-stage-3-follow-ups) | Separate policy selection and affected-loop verification; not default Stage-4 blockers |
| **4 — Pending modalities, Decision & Files** | Decision extensions, Files/Uploads, and unselected media extensions | Verified request/result contracts, media bounds, resource isolation, cancellation, and client loops |
| **5 — Unscheduled follow-ups** | Citations, tool discovery, hosted tools, server-side compaction, Batch, and Realtime | Explicit per-slice design selection and scheduling prior to implementation |

### Consolidation queue

Resume at the first unblocked row, in order. Check the current code and [issue register](unscheduled-issues.md) before assuming a finding still holds. Keep one independently verifiable change per slice. Remove its row with the verified change; Git owns completed work. If blocked, record the exact missing decision or evidence here and link the issue rather than silently broadening scope. Apply the [verification gates](../development.md#verification-gates) and [partial-delivery exit](#partial-delivery-exit).

| ID | Remaining work | Exit evidence or decision gate |
|---|---|---|
| C01 | Diagnostic OAuth maintenance (`src/bin/upstream`) | Use the pinned binding under lock. No profile scan, redundant exchange, replacement-account mutation or automatic retry of manual-only verification. Test synthetic drivers, not real accounts. |
| C02 | Generation failure handoff (`generation/intake.rs`, `body.rs`) | After publication, a classified error and a stalled reader release the upstream and permit within the [failure bound](../architecture/runtime-and-routing.md#semantic-stream-normalization). No replay or false success. |
| C03 | Files metadata (`tasks/files.rs`) | Intersect deployment and task response limits on create, reconciliation and delete. Preserve uncertain-delete semantics. Treat outbound multipart limits as a separate contract question. |
| C04 | Decision diagnostics (`diagnostics.rs`) | Both HTTP families and embedded evaluations identify Decision; retain distinct client error formats. |
| C05 | [Post-call text replay](unscheduled-issues.md#protocol-boundaries) | Select the Chat-only loss rule before reordering. Check single and interleaved calls, adjacent results, intact IDs and unchanged source/Responses order. |
| C06 | [Cache attribution](unscheduled-issues.md#routing-qualification) | Separate observable target and usage from unobserved forwarded key. Define a bounded discriminator before changing routing; no broader sweep. |
| C07 | [Agent workflows](unscheduled-issues.md#content-and-client-qualification) | Select one current client and binding with a reachable gap; distinguish full tool continuation from reduced inventories and synthetic checks. |
| S01–S03 | Route policy, image candidate order, standalone request construction | Use the [review triggers](#incremental-architecture-and-verification) below. Share demonstrated duplicate decisions, not task lifecycles. |
| S04–S06 | Projection, execution state and CLI/catalog consistency | Trace one field or transition per change. Retain separate publication, EOF and acknowledgement; remove indirection only with caller evidence. |
| V01–V05 | Tests and development cost | Group by observable failure, prune only redundant cases, preserve independent oracles and [gate boundaries](../development.md#verification-gates). Measure clean/edit build time and disk footprint before profile changes. |
| D01–D06 | Documentation and context | Correct stale paths and claims, link to owners, triage unresolved evidence, prune duplicate guidance. Verify a fresh reader can locate a binding, a replay rule and the affected checks without session history. |

Exit when the primary workflows are protected, remaining limitations have explicit re-entry criteria and a fresh maintainer can locate each changed rule and its check. Do not require an empty issue register, a rewrite or a line-count target.

### Incremental architecture and verification

Apply these checks when the queue touches the corresponding boundary. Prefer directional fixtures for wire transformations and bounded models for competing transitions.

| Trigger | Next slice and exit |
|---|---|
| Delivery review | Trace publication, content readiness, validated EOF, local acknowledgement and health settlement to their writers. Use the [handoff model](../development.md#bounded-handoff-check) and Rust cancellation tests to guard any simplification. Keep these milestones distinct. |
| Recovery change | Model [same-target recovery](../architecture/runtime-and-routing.md#bounded-same-target-retry) separately. Check one target, at most two serial sends and no new send after publication. Exercise delayed EOF, trailing failure and cancellation in Rust before sharing any terminal predicate. |
| Next public resource route | Before activation, make error format and private-capture eligibility explicit at ingress, independent of diagnostic labels. Check authentication before body reads, unknown paths, Files, Video and JSON file edits with capture enabled. |
| Next binding or projection change | Share only duplicated decisions: ordered image candidate resolution, or one target capability used by discovery, preflight and preparation. Check accepted and rejected cases against independent wire expectations. |
| Credential or upload lifecycle change | Select one competing operation pair: renewal versus restart/removal, or file leases versus delete. Require crash/restart or cancellation tests; model only unresolved interleavings. Keep real [account qualification](unscheduled-issues.md#routing-qualification) separate. |
| Next client or media qualification | Pick one [current workflow gap](unscheduled-issues.md#content-and-client-qualification) or delivered media profile. Verify the affected client and binding separately from synthetic SDK checks. Preserve independent Stage 4 progress. |

### Stage 4 pending scope

Every pending slice follows: pin official contracts → implement one coherent slice over immutable source IR → supply independent directional wire↔IR tests & L5 failure checks → run offline baseline & SDK gates → remove completed slices from this page.

| Package | Scope | Exit criteria |
|---|---|---|
| **Decision API extensions** | Individually selected [cross-family directions](../proposals/decisions-api.md#cross-family-directions) across OpenAI, TypeSafe and Gemini upstreams | Directional request/result association, outcome checks, and real client SDK acceptance for each public mapping |
| **Remaining Files & Uploads** | Owner-scoped metadata list, content retrieval, and bounded chunked uploads; additional file purposes and consumers require separate selection | Stable pagination, byte and EOF integrity, bounded upload state and part association, cancellation and expiry cleanup, and SDK loops |
| **Video extensions** | Unselected additional providers, reference media, edits/extensions and artifact or job lifecycle extensions | Select and qualify each extension without widening current task authority |
| **Image & Audio extensions** | Optional OpenAI `mask` on Edit, `partial_images` preview SSE on static targets, native ratio/resolution tiers; Audio Translation, progressive non-SSE binary Speech, and subtitle/diarized ASR | Explicit contract selection and conformance per extension; existing static behavior stays protected |

Additional Decision SDKs, media, controls, and Provider dialects remain [unscheduled](unscheduled-issues.md#decision-qualification); they do not gate the next Decision slice.

### Stage 5 backlog

All Stage-5 work remains unscheduled. [Stage 5 proposals](../proposals/stage5-backlog.md) own citations, tool discovery/web search, hosted execution, compaction, Batch, and Realtime designs; inclusion is not activation approval.

## Pending decisions

| Issue | Status | Next step |
|---|---|---|
| Conditional tool adaptations | `generation.alias-tool-namespaces.v1` and `generation.wrap-plain-custom-tools.v1` delivered; remaining [Stage-3 follow-ups](unscheduled-issues.md#conditional-stage-3-follow-ups) unscheduled | Select policy and affected-loop acceptance if `S3-T7` (tool examples) is requested |
| Ordered control null/reset | Optional-null reset/default meanings unqualified | Qualify field-specific semantics before broadening admission |
| Counting estimate precision | Coarse byte fallback vs. open proposal profile | Reconcile scope, input coverage, and provenance before activating counting |
| Execution controls & probability reports | Unselected | Keep pre-dispatch validation, existing text-report contracts, and per-API error classification |

## Deferred work

### Deferred Generation semantics

- Audio translation (`POST /v1/audio/translations`; OpenAI deprecated `whisper-1` and `/v1/audio/translations` on 2026-08-26 for shutdown on 2027-02-26 in favor of Realtime translation).
- Turn-scoped system messages (`clear_at`), tokenizer-unbound `logit_bias`, multi-candidate (`n > 1`) execution, and generated audio/video inside Chat beyond basic static audio.
- Experimental stateful persistence (`store: true`, reference continuation, stored-resource operations) until explicitly enabled.
- Native no-output cache prewarming.
- `POST /v1/messages/count_tokens` (returns `404`; reopening requires upstream reliability criteria and coarse estimation provenance).
- Non-Generation discovery (`GET /v1/morphiecore/models` covers Generation Text and assessed image inputs; standard `/v1/models` and `/v1/morphiecore/capabilities` cover activated standalone tasks and Embeddings).
- Unified citation delivery ([1C proposal](../proposals/stage5-backlog.md#1c-design-messages-citations)) and hosted tool discovery/web search ([Stage 5](../proposals/stage5-backlog.md#deferred-tool-discovery-and-web-search)).

### Deferred acceptance

| Target | Condition for acceptance |
|---|---|
| Remaining non-image multimodal real checks | Real-service qualification per unverified Audio/Video profile |
| Current-client image replay | Selected image client profile verification |
| Real multi-provider failover | [R09](unscheduled-issues.md#routing-qualification) prerequisites: independent compatible account pairs and fault injection |
| Claude Code acceptance | Beta headers, counting, and citation contracts |
| `pi`, `opencode`, and `codex` maintenance | Primary verified clients; parser/stream/replay behavior remains the client-integration oracle |

### Only if needed

- SSE keep-alive comments during prolonged delays.
- Conversation prefix-derived affinity without conversation IDs.
- Caller-configured first-content timeout thresholds.

## Not planned

- Direct inference-engine integration (llama.cpp, SGLang, vLLM).
- Raw wire passthrough, post-encoding JSON monkey-patching, or weakened schemas.
- Synthetic tool result generation, orphan role remapping, or automatic capability inference from upstream errors.
- Conversation hashing, LLM-based prompt routing, ingress load balancing, concurrency leasing, or token-rate reservation.
- Refusal retries across alternative models, sub-turn switching, or dynamic effort modulation.
- Gateway-hosted plugin execution or Provider-managed persistent background generation outside selected async job contracts.
- Unregistered Provider bindings, subscription-token guesswork, or historical protocol compatibility shims.

## Integration handoff

Carrier availability in codecs does not imply public route admission; route admission is governed explicitly in [topology compilation](../../crates/morphiecore-catalog/src/topology/compile.rs) and the [failover baseline](../architecture/runtime-and-routing.md#failover).

### Partial-delivery exit

1. Preserve verified primary client workflows (Haiku Messages, DeepSeek Chat, Grok Responses, Qwen Responses, Google Interactions, and Codex CLI Responses/Messages/Chat tool loops) using isolated current `pi`/`opencode`/`codex` drivers.
2. Verify each selected slice before claiming completion; deferring an unresolved subcase does not block independent slices.
3. Run the offline baseline and applicable SDK gates before committing; classify remaining observations in [Unscheduled issues](unscheduled-issues.md#unscheduled-issues) (`R*` tracking labels are traceability only, not a release checklist).

### Public route activation review

Before activating new public route carriers: classify every field on the [conversion ladder](../architecture/adaptation.md#conversion-ladder), verify preflight/preparation agreement, confirm routing/cancellation invariants, and pass offline baseline + SDK acceptance.
