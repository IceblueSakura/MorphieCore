# Unscheduled Issue and Limitation Register

This page is the single register for unresolved operation/client boundaries, qualification gaps, and conditional tool follow-ups. The [roadmap](index.md#planned-order) selects scheduling and future entry gates; recorded issues do not reopen the delivered baseline.

See [Roadmap Main](index.md) for current priorities, deferred work, and non-goals, and [Architecture](../architecture/index.md) for accepted system contracts.

## Contents

- [Unscheduled issues](#unscheduled-issues)
  - [Tool guarantees](#tool-guarantees)
  - [History and replay](#history-and-replay)
  - [Content and client qualification](#content-and-client-qualification)
  - [Decision qualification](#decision-qualification)
  - [Protocol boundaries](#protocol-boundaries)
  - [Routing qualification](#routing-qualification)
  - [Maintainability](#maintainability)
- [Deferred protocol follow-ups](#deferred-protocol-follow-ups)
  - [Conditional Stage-3 follow-ups](#conditional-stage-3-follow-ups)
    - [Tool verification and scope gates](#tool-verification-and-scope-gates)
  - [Retained rejections](#retained-rejections)

## Unscheduled issues

This is the single register for unresolved operation/client boundaries and qualification gaps.

Only issues explicitly selected in the [roadmap](index.md#planned-order) gate future work; all others remain unscheduled and none reopens the delivered baseline.

Reopen only after a concrete unmet contract, target/profile, prerequisite and bounded acceptance plan are selected.

Review IDs remain traceability labels, not a second phase queue.

[Development](../development.md#overall-acceptance-status) summarizes overall acceptance; [Architecture](../architecture/index.md) owns accepted contracts and service limitations.

Generation uses standard downstream APIs only. Uncarriable ordinary signatures follow the [field-level rejection contract](../architecture/history-and-replay.md#stateless-api-boundaries). R04/R08 and Bailian structured-output variability remain excluded. R09 real-account failover remains unscheduled.

### Tool guarantees

| Issue | Current boundary | Re-entry / decision |
|---|---|---|
| Google strict function guarantees (R05) | The [qualified subset](../architecture/provider-dialects.md#google-strict-function-arguments) includes nullable fields, bounded local references and no-call equivalence. Enabled-call length/pattern/general-composition and serial guarantees still reject; full current-Agent profiles remain unqualified. | A concrete current-Agent need and native carrier evidence first. Gateway argument validation or a call-publication barrier needs explicit selection of failure semantics and streaming latency before implementation. No argument repair, automatic retry, schema deletion or strictness disabling. Broader reference semantics need their own bounded design. |
| Effective output ceilings and recovery | Non-Qwen Bailian reply-ceiling enforcement and Haiku same-process cap-switch recovery remain unqualified; preparation receipts and GLM JSON smoke do not close them. | Select the exact client/model/control transition and a bounded real enforcement/recovery story; preserve independent byte/time bounds and honest length terminals. |

### History and replay

| Issue | Current boundary | Re-entry / decision |
|---|---|---|
| Google ordinary-signature boundary (R02/R06) | Standard stateless delivery rejects ordinary call signatures without a lawful carrier. Experimental managed Responses remains disabled; [fields and reasons](../architecture/history-and-replay.md#stateless-api-boundaries) own the limitation. | Reopen only with an official standard carrier and concrete client need; no private replay profile or client adaptation is scheduled |
| Real Haiku protected output (R01) | Current OpenCode's original Chat loop and an explicit adaptive/medium discriminator produce no protected owners; existing carrier repair remains verified. | Resume when the same profile actually yields protected output. Missing activation alone does not justify another repair or automatic effort-to-activation mapping. |
| Interactions signed-call authority | Existing scoped decoding recognizes a call signature, but pinned ordinary-call types and observed issuance do not establish a current official carrier. | Select current primary schema and an actual sample before expanding qualification; if observed, standard stateless delivery retains its explicit attachment rejection |
| DeepSeek Responses replay without message `id` | OpenCode's next request after a `deepseek-v4.1-flash-1017` turn returns HTTP 400 `invalid_request` through the public gateway, reproducibly. That model's Responses output carries bare UUID message and reasoning ids, while GLM, Grok and GPT return `msg_`/`rs_` ids and replay successfully. The failing history holds an assistant `message` item without `id`; the client is inferred, not verified, to drop ids that lack the prefix. Replaying that item with any `id` (`msg_…` or the UUID) or as a plain `{role, content}` message succeeds; removing the reasoning item, `phase` or `include` does not. pi keeps ids and passes. The rejecting layer (intake or target) and the serving binding are not localized. | Localize the rejecting layer and the id source from an exact request/target trace, and recheck the current official Responses input-item schema for id-less assistant messages. Then select between gateway-minted `msg_`/`rs_` aliases for non-prefixed native ids and admitting id-less assistant messages under the [conversion ladder](../architecture/adaptation.md#conversion-ladder). Do not rewrite history, drop reasoning or retry with altered input |

### Content and client qualification

| Issue | Current boundary | Re-entry / decision |
|---|---|---|
| Standard-only real Agent qualification | Current installed-client loops cover standard history, summaries and recovery, not the complete personal extension/tool inventory. Report retention, target schema admission and extension-local preference resolution are repaired; current native-provider serialization and target preparation agree on synthetic preferred/required inventories. The Go root-composition limitation below remains, and neither those checks nor source publication activates the installed extension or qualifies a complete personal Agent loop. | Select concrete remaining client/workflow acceptance after loading the repaired extension. Reuse unaffected evidence; reduced inventories and optional preferences do not authorize dropping explicit guarantees |
| Go Messages top-level tool composition | Go rejects root `anyOf`, `allOf` and `oneOf` even for non-strict tools; root composition also rejects in no-call mode. Target-local preflight now returns an indexed composition rejection before dispatch instead of surfacing an upstream 502. Nested composition remains supported. The original `job_manage`, `job_wait`, `ast_result` and `todo` root schemas still lack a selected equivalent Go carrier, so the full inventory is not qualified. | Re-enter only for a source-supported equivalent carrier or an explicitly selected client inventory. Do not delete tools, erase constraints, wrap arguments or infer that local rejection qualifies the Agent loop. Go accepts the 16/17 array-item-union controls; traversal asymmetry alone does not justify stricter rejection |
| Messages literal-label recall (R13) | Scoped upstream omission: the unchanged five-request audit preserves ordered instructions/history/tools/effort, and complete native text equals delivered/client text on the failed recall. | No further recall sweep or prompt/history rewrite. Re-enter only on concrete new project-owned divergence; preserve the exact-label failure and distinguish incomplete captures from verified attribution. |
| Small MiniCPM tool/answer emission | ModelBest MiniCPM-V-4.7-1B has returned tool-shaped ordinary text without structured calls; minicpm5-1b has returned a reasoning-only final turn. These remain upstream emission observations; the gateway preserves the returned type. | Re-enter only on exact request/output evidence of a project-owned divergence. Never execute tool-shaped text or promote reasoning into answers. |
| Additional registered-service failures | Go MiMo-Pro streams have shown interruptions whose source boundary remains unqualified. The retired Nemotron ID's 502 was not attributed; the [replacement NVIDIA model](../refs/2026-11-13-model-catalog-expansion.md) completes minimal native text requests. | Require exact upstream status and terminal evidence for any failure on a current binding. Preserve interruption and avoid speculative retries, timeout increases or argument repair. |
| Go Messages minimal diagnostic admission | The fixed non-streaming `morphiecore-upstream probe` request for `claude-haiku-5-5` returns HTTP 400 with both the current and previous deployed diagnostic binaries. Error bodies remain suppressed; the rejected request prerequisite is unknown. This does not requalify or invalidate the separate production streaming profile. | Localize the native request/header prerequisite through safe classified evidence before changing diagnostic defaults. Do not infer a codec failure from HTTP status alone or weaken response validation. |
| Remaining service capacity evidence | Some subscription/native/router candidates still have unknown total/input/output capacities; mixed routes retain unknown common values and client planning fallbacks. [Sources and scope](../refs/2026-10-26-model-discovery.md) identify the unresolved declarations. | Exact service-qualified integer evidence or an explicit trusted deployment declaration; do not expand ambiguous abbreviations or inherit another service's limits |
| Step 5 Preview retirement | OpenRouter no longer lists endpoints for `stepfun/step-5-preview`; native Chat and Responses return 404 for both text-only and image requests. The separate stable `step-5` ID works through OpenRouter Chat, including a downstream Responses image. Native Responses streaming fails event intake with `codec.invalid.settings_conflict` for text and images and is not registered. | Activate the stable Chat binding explicitly where needed, then remove Preview from deployment models and retire its old binding. Do not repoint the Preview identity or reuse its replay provenance. Investigate native Responses only against the failing event settings shape. |
| OpenRouter Muse Ember intake | `openrouter-ember-chat` and `openrouter-ember-responses` return gateway 502 for stateless text and tool requests. No selected Ember path has complete service acceptance. The [failed-only Responses mapping](../architecture/adaptation.md#protocol-baselines-and-provider-dialects) preserves failure classification; it does not establish availability or qualify mixed-format Chat `reasoning_details`. | Localize the exact target failure; do not infer the Luna SSE cause or weaken reasoning/terminal checks |
| MiniMax M3.1 Flash intermittent tool stream | A Go tool request returned HTTP 200 but ended without a completed downstream response. A deliberate repeat completed with the expected function and arguments; text also completes. The first interruption remains unexplained. | Re-enter on a captured native failure and exact stream boundary. Keep partial output honest; do not erase the failed observation or add hidden retries |
| TokenPlan account availability | Earlier GLM and Qwen4 preview calls hit rate limits or SSE `insufficient_quota`. Later minimal Chat and Responses calls for Qwen4-Max, Qwen3.8-Max, and GLM-5.3 completed with the same account. Directory membership does not prove current quota or an Agent tool loop. | Classify a renewed upstream quota failure independently; restore usable account quota or entitlement before retesting, without changing credentials or retry policy implicitly |
| TokenPlan Qwen4-Max full-extension pi qualification | Default Responses streaming and stateless summary/ciphertext tool continuation pass through the fixed binding on a temporary gateway. The historical preview failure does not qualify the production model with the full installed extension inventory. [Model contract](../refs/2026-11-13-model-catalog-expansion.md) | Recheck current pi with its complete installed extensions against the fixed gateway; use untouched history and actual tool execution |
| Unverified dialect candidates | No selected rule for a Grok Responses `[DONE]` trailer, alternate Zhipu/Xiaomi call indexes, or mixed OpenRouter Chat `reasoning_details`. | Require an exact affected target and original wire-shape evidence before changing decoding; retain strict identity and terminal checks |
| DeepSeek strict-schema source discrepancy | The beta Chat/Responses endpoints accept a strict schema containing `minLength`, although the strict guide excludes it. Ordinary/non-strict requests and tool/history continuation are qualified for the unified beta default; accepting a schema does not establish enforcement. | Keep current strict-schema validation and explicit strictness. Broaden enforcement claims only with an independently discriminating argument/schema case and current authoritative semantics |

### Decision qualification

The [qualified Decision profiles](../usage/api-reference.md#decisions) do not generalize to other bindings or primitives. The [roadmap](index.md#stage-4-pending-scope) schedules individually selected cross-family mappings; the following gaps do not gate that work.

| Gap | Re-entry criterion |
|---|---|
| Additional SDK profiles | Select and pin an official JavaScript/TypeScript consumer; verify its own discovery, request, answer, error and cancellation behavior. |
| Broader native inputs and controls | Select a concrete client need for role-bearing history, structured rubric/instructions, cache/attribution controls, binary criteria, extended context, media or `SingleBox`. Pin carriers and limits independently. |
| Additional upstreams and primitives | Select an exact target. Resolve Perplexity grouping and span coordinates, Cloudflare truncation, or the unpinned schemas for other dialects before exposing them. |

The [extension proposals](../proposals/decisions-api.md#deferred-extensions) record the target-specific design questions and checks.

### Protocol boundaries

The [source and feasibility recheck](../refs/2026-10-27-client-ir-boundaries.md) supports these retained dispositions. Current strict parsing, resource, replay and terminal guarantees remain in force.

| Issue | Current disposition | Reopen or complete when |
|---|---|---|
| Chat custom-tool SSE | Retain standard rejection; investigate upstream intake and downstream delivery separately | Official event contract resolves the disagreement, or a separately selected dialect/client contract supplies independent wire/consumer evidence |
| SIWC Responses tool continuation | Flat root declarations use equivalent inline carriage, stable cache sessions are qualified, and unqualified historical `ToolCall`/`CustomCall` items matching the default `functions` namespace are admitted (covered by synthetic gateway conformance and Codex CLI loopback). Real endpoint tool/reasoning continuation remains a separate current-Agent qualification pending operator credentials. | Select the bounded current-Agent loop with unchanged returned history; no alternate billing route or credential change is implied |
| Chat upstream final usage | Duplicate nonnull final reports remain unqualified at the emitter | A concrete upstream profile and independently observed report sequence |
| Nonempty Messages tool opener plus nonempty fragments | Retain rejection, including a complete-fragment negative regression; complete opener plus zero-byte deltas remains supported | Authoritative replacement/merge semantics exist |
| Bounded token-budget adjustment | Model-maximum clamp selected; broader formulas deferred; native effort and existing validation preserved | An authorized target plus failing request, limit provenance, useful reserve, finite maximum and infeasible behavior qualify a target-local rule |
| `user:null`, Chat refusal requiredness | Preserve current intake | Service contract clarifies the discrepancy or a selected strict consumer exposes a concrete failure |
| Legacy function carriers | Retained rejection | A real client needs a constrained association/default/conflict/history contract |
| Broader settings echo and richer output grouping | Case-specific ladder application | A concrete failure has an exact mapping or a bounded approximation; preserve report authority and content-coordinate ownership |
| Messages custom-input wrapping | Delivered for grammar-free plain custom text (`generation.wrap-plain-custom-tools.v1`) alongside reversible namespace aliases (`generation.alias-tool-namespaces.v1`); explicit Lark/regex grammars still reject (L5) and Chat custom-tool SSE remains unimplemented | Extend only if a separate contract covers custom SSE chunks or an authorized grammar target |
| Assistant text after a call toward Chat targets | A Messages assistant turn `[text, tool_use, text]` lowers to Chat as `assistant(content, tool_calls)`, `assistant(text)`, then the tool results, which strict Chat services reject. The Chat stream decoder now closes text at the first call, so a rare Chat upstream that emits content after its calls produces this history shape. | Select a Chat regrouping rule for post-call assistant text, such as one named approximation that joins it into the call-bearing message, with independent request expectations |
| Token scope and SDK drift | Investigate only the selected target/field; no automatic source-pin promotion | A bounded budget rule or reviewed version change has independent expectations and a reachable target path |

### Routing qualification

The [routing boundaries](../architecture/runtime-and-routing.md#failover) and credential-lifecycle authorization remain unchanged. Additional cache-affinity test items await user supplementation; do not invent or launch that broader suite.

| Issue | Current boundary | Re-entry / decision |
|---|---|---|
| OAuth primary-path qualification | Synthetic authorities cover verification, rotation, uncertain-state quarantine, queued publication and graceful shutdown. OpenAI/SIWC and Grok login/verify → bounded request → refresh → request, including use of replacement material, remain unqualified against real authorities. | Authorize lifecycle operations for named accounts, define request/output/time bounds, then verify through the project loader and redacted receipts. Include interrupted-renewal restart state; never inspect or reuse uncertain token material |
| **R09 — Real account-compatible failover** | [Real stateless JSON/SSE replay isolation passes](../development.md#overall-acceptance-status). Loader evidence reports one enabled declared account per Provider; no independent compatible pair is qualified. Unscheduled; does not gate Stage 4. | With independent compatible accounts on one authorized same-model route, verify A success/affinity, a bounded A failure without switching inside that request, B selection on a new request with A-private replay omitted, then B success/stickiness. Define fault injection and budgets first; provisioning new credentials requires separate approval. Same-key aliases, different-model switching and synthetic authorities do not qualify this real-account gate |
| Whole-prefix cache misses in conversation (to investigate) | Through the public gateway with a stable conversation, some requests whose prefix extends one that just ran report zero or partial cache reads. Two distinct shapes, observed with pi (Responses downstream, 36 three-round sessions plus 6 step-wise sessions with 3–4k increments) and independent of reasoning effort (`off` to `high`) or a 20 s pre-request delay. `nemotron-3.5-super-vl-120b-a12b` is deterministic: the request after each large tool result in rounds 1 and 2 reads 0, round 2's first request reads 80%, and later requests read 94–98%; the step-wise runs repeat the same per-request percentages exactly. Captured client bodies are append-only with a stable `prompt_cache_key`, so the client does not break the prefix. The model is a hybrid state-space design, so checkpoint-aligned prefix caching in the upstream is the likely cause (inferred, not observed). `gpt-6.2-sol` is random and concentrated early: 15 of 45 requests at positions 2–4 of a fresh conversation missed against 1 of 43 from position 5 onward, with whole-prefix zeros or reads limited to the first 1024-token block. Earlier mid-conversation misses (3 of about 23 post-cold requests at round-3 boundaries) fit the same picture but were not separated from it. GLM, Grok, DeepSeek, Haiku and Gemini showed no such miss. Gateway-side target selection and the forwarded cache key were not observed, so a fresh-conversation affinity warm-up is a hypothesis only. | For `nemotron-3.5-super-vl-120b-a12b`, confirm with the upstream owner or a direct upstream request that the misses follow checkpoint alignment; no gateway change is expected. For `gpt-6.2-sol`, repeat fresh three-round sessions with [exchange capture](../architecture/runtime-and-routing.md#configurable-exchange-capture) and conversation ID logging on, then compare the selected target and forwarded cache key at early misses against later hits. Classify as gateway affinity, carrier projection or upstream behavior before changing anything without adding retries, request rewriting or cache-key synthesis. Does not widen the cache-affinity suite beyond this repeat |
| Optional affinity restart continuity | Unselected; current bounded success-updated affinity is in-memory. It does not make Responses history durable | Select opt-in, bounded private hashed keys/target fingerprints, corruption handling, stale-identity rejection, privacy and shutdown behavior before implementation |

### Maintainability

These structural observations from the 2026-11-21 review need a design selection; none is a known behavior defect.

| Issue | Current boundary | Re-entry / decision |
|---|---|---|
| Standalone task topology types | Images, speech, transcription and embedding routes repeat endpoint/route/entry shapes. | Select one shared task topology type when a new task or a second binding per task is scheduled |
| Standalone task request construction | Task requests are assembled field by field and validated at use. | Introduce validated constructors with the next task-request change |
| Derived local scopes | `LocalScope::DERIVED` identities are allocated at several call sites. | Centralize allocation when a new derived owner is added |
| Rule identifiers | Disposition rule IDs are spread across codec modules and the lowering table. | Select a single registry if rule drift or duplicate IDs are observed |
| Credential reads | Borrowing takes the store's exclusive brief lock for read-only access. | Introduce shared-lock reads if contention is measured under renewal or many accounts |
| Catalog order in tests | Some tests index catalog bindings by position (for example `messages_bindings()[0]`). | Look bindings up by identity when the catalog gains another entry of that kind |

## Deferred protocol follow-ups

Conditional tool packages and retained rejection boundaries are collected here; all unscheduled qualification issues live in the [shared register](#unscheduled-issues). Apply the accepted [conversion ladder](../architecture/adaptation.md#conversion-ladder), [field handling](../architecture/adaptation.md#field-handling), [projection principles](../architecture/adaptation.md#clientir-projection-principles) and [stream normalization](../architecture/runtime-and-routing.md#semantic-stream-normalization).

### Conditional Stage-3 follow-ups

These existing-tool compatibility improvements belong to Stage 3, not modality expansion or hosted execution. They remain **conditionally scheduled after the core**, requiring separate policy selection. They do not block Stage 4 or optional Agent qualification by default; if a selected acceptance lane requires one, make that package an explicit prerequisite for that lane. Deferred packages remain here rather than being silently activated or treated as complete.

| Package / entry | Scope | Exit check |
|---|---|---|
| **S3-T5 — Namespace aliases** (`generation.alias-tool-namespaces.v1`, delivered) | Reversible leaf names through request, selection, return and history; reuses candidate/delivery ownership | Verified: duplicate leaf names, reorder/append/remove stability, original client identity, candidate isolation, JSON/SSE/retained agreement, and Codex CLI loopback |
| **S3-T6 — Plain custom-text wrapping** (`generation.wrap-plain-custom-tools.v1`, delivered) | Grammar-free custom text through single-string object wrappers and inverse delivery; explicit Lark/regex grammars still reject (L5) | Verified: exact completed text and original call kind, bounded strict buffering, non-executable failure on partial/cancelled/malformed calls, and cross-protocol semantic tests; live Provider checks separate |
| **S3-T7 — Tool examples projection** / content-policy selection | Bounded labelled examples in descriptions when no native examples carrier exists | Example order/content and absent-versus-empty meaning remain deliberate; schema, selection and strictness unchanged; token/cache/salience loss recorded |

#### Tool verification and scope gates

Verification is layered rather than every field multiplied by nine:

- Extend existing semantic and SDK tool-history fixtures with independent wire→IR and IR→wire expectations. Nine ordinary loop cells cover route composition; family-specific tests cover distinct losses and failures, not redundant permutations.
- Check JSON/SSE and retained-view agreement, partial arguments, raw-string authority, distinct item/call IDs, error results, cancellation, bounds, EOF and replay isolation. New alias/wrapper mapping must finish before publication and cannot depend on clients returning diagnostics.
- Reuse `tests/sdk/openai_tool_history.rs`, `tests/sdk/messages_tool_loop.rs`, existing semantic tool/schema/stream cases and installed-client drivers. Keep official baseline assets and real SDK consumers; do not create a parallel fixture framework.
- Current installed pi/OpenCode versions are recorded at execution time, without downgrade. Preserve successful default tool/history loops, including strict Chat and Responses inline declarations. Client-history normalization belongs in the codec; fixtures and transparent forwarders must not repair request bodies.
- Reuse the [offline baseline](../development.md#offline-baseline) and [SDK gate](../development.md#sdk-loopback-gate) per implementation slice. Real Provider/model qualification is separately selected and bounded; synthetic acceptance does not certify endpoint behavior.

Risks that change the plan:

- Unknown root/inline precedence prevents computing a faithful source active set for colliding definitions; scope that approximation to known cases, while preserving native shapes when possible.
- Missing custom-SSE carriers or lawful returned-role replay prevent complete advanced-family loops. Keep those boundaries explicit; ordinary function work need not wait for a speculative transport.
- Explicit strict, selected-tool, cardinality or serial guarantees with no target carrier remain rejected unless that concrete guarantee downgrade is selected. Do not repair by schema deletion, automatic prompting or a new silent fallback.
- S3-T5–S3-T7 require their own policy selection and affected-loop acceptance; textual tool-history annotations, media relocation and grammar-to-prose remain outside the scheduled packages.

Tool discovery, hosted/programmatic execution and new unselected endpoints remain outside these tool packages. Client-history annotations use their separate [L2 contract](../architecture/adaptation.md#semantic-equivalence-compatibility). Public capability metadata must describe conditional mappings honestly; general protocol or SDK presence is not a per-model promise.

### Retained rejections

These L5 boundaries and invariant guards constrain future work. Endpoint-specific entry conditions live in the [issue register](#protocol-boundaries).

| Boundary | Retained |
|---|---|
| Chat → IR | `n > 1`, `web_search_options`, nonempty `logit_bias`, `store:true`, `moderation`, legacy `functions`/`function_call`/`role:function` |
| Responses → IR | Hosted tools/items, unselected includes, background execution, active conversation/prompt/moderation/context-management operations and item references remain rejected. `store:true`, nonnull `previous_response_id` and stored-resource operations are [experimental and disabled](../architecture/history-and-replay.md#stateful-history) |
| Messages → IR | `between_tools`, message-local null/reset and unselected format/task-budget controls, `clear_at`, root task budgets pending selection, `container`, `mcp_servers`, context management and compaction, server tools and non-direct callers, block-binding `"error"`, `inference_geo`, enabled citations, null root output effort/format pending field evidence |
| Request → target | Media, tools or explicit content/schema constraints without a carrier; explicit strict guarantees without a carrier or selected relaxation; `stop` without a carrier; compaction without a carrier; explicit history-read intent that cannot be carried. Output ceilings and [Bailian function strictness](../architecture/provider-dialects.md#shared-aliyun-billing-dialect) follow their selected loss dispositions |
| IR → client | Chat custom-call SSE; Responses SSE cancellation; unknown Chat/Messages stop causes without an evidence-backed map; non-object Messages tool input other than an empty string; tool names outside the Messages grammar (call IDs project under `messages.project-call-ids.v1`); call ID or name lengths beyond the Chat/Responses client limit; blocking safety reports; retraction of published accounting |
| Invariants | Credential/origin/trust selection, replay origin and format trust, client file IDs, resource bounds, malformed known values, terminal honesty, incomplete tool input never executable |

The [pinned Anthropic SDK](../../tests/upstream/sources.lock.json) types already include `between_tools`, optional-nullable output configuration and zero-token cache prewarming; their rejections are capability-selection gaps, not invalid syntax. Nonempty Messages tool openers followed by nonempty fragments concern native upstream SSE intake, not Client request intake.

