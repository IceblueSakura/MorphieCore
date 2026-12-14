# Development

This page summarizes overall acceptance status and shared development conventions. [Architecture](architecture/index.md) owns accepted contracts, [Roadmap](roadmap/index.md) owns remaining work and gates, and [Usage](usage/index.md) owns setup and operation.

Acceptance notes are temporary development material. Keep the overall result and remaining boundaries here, not historical run classifications, execution dates, tested-version inventories, command recipes or per-run reports. Reusable checks belong in code and tests; protocol research and source pins belong in [References](references.md).

## Contents

- [Overall acceptance status](#overall-acceptance-status)
- [Environment](#environment)
- [Test layout](#test-layout)
- [Upstream test sources](#upstream-test-sources)
  - [Source links and updates](#source-links-and-updates)
- [Verification gates](#verification-gates)
  - [Offline baseline](#offline-baseline)
  - [Bounded handoff check](#bounded-handoff-check)
  - [SDK loopback gate](#sdk-loopback-gate)
  - [Installed-client acceptance](#installed-client-acceptance)
  - [Real Provider checks](#real-provider-checks)
  - [Reverse-proxy delivery gate](#reverse-proxy-delivery-gate)
  - [Documentation checks](#documentation-checks)
- [Test selection and pruning](#test-selection-and-pruning)

## Overall acceptance status

Upstream and downstream stateful APIs are [experimental and disabled](architecture/history-and-replay.md#stateful-history) until explicit user activation. Model adaptation and issue repairs exclude stored/managed continuation and resource-operation acceptance; stateless tool/history, cancellation, replay isolation and terminal honesty remain required.

The Generation baseline has met the selected [partial-delivery exit](roadmap/index.md#partial-delivery-exit). The standard-only contract and simplified coordination pass offline regression, connected SDK checks and isolated current pi/OpenCode/Codex workflows. Representative real Provider evidence remains applicable only to unchanged contracts; standard-only real workflows and OAuth primary-path qualification stay in the [issue register](roadmap/unscheduled-issues.md#unscheduled-issues).

| Area | Overall status |
|---|---|
| Generation and protocol integration | Chat, Responses and Messages cover JSON/SSE, tools and native reasoning/history, plus reversible namespace aliases (`generation.alias-tool-namespaces.v1`) and grammar-free plain custom-text wrapping (`generation.wrap-plain-custom-tools.v1`). [Interactions](usage/client-requests.md#google-interactions) supports both directions, with gateway and `google-genai` loopback coverage for stateless JSON/SSE and tool replay. Ordinary signatures without a standard carrier reject explicitly. |
| Agent workflows and discovery | Isolated pi/OpenCode tool, recall, summary and recovery workflows, plus Codex CLI Code Mode (`gpt-6.2-sol`) and cross-protocol Messages/Chat namespace-alias loops, are accepted. Gateway discovery reaches Pi model storage and session planning. Client, binding, and live Provider qualifications remain separately scoped. |
| Runtime and credentials | Synthetic checks cover bounded retry, delivery and cancellation, credential isolation, OAuth renewal and pending verification. |
| Diagnostics | Synthetic checks cover JSONL privacy and correlation across request/attempt and OAuth lifetimes, bounded queue loss and file-writer failure isolation. See the [observability contract](architecture/runtime-and-routing.md#observability). |
| Standalone tasks | Independent Embeddings accepts text, selected scoped tokens and float/Base64 output. Text and variable-width delivery are qualified through the gateway and OpenAI SDK on [direct OpenAI, DashScope and Gemini](usage/api-reference.md#embeddings). [Images](usage/api-reference.md#static-image-generation) cover standard OpenAI Generate, direct-input multipart Edit, `png`/`jpeg`/`webp` + `output_compression` (bounded `delivery.ffmpeg`), and preview/completed SSE (`n = 1`) across GPT Image 2.6, Qwen Image 3.0 Pro, Gemini Nano Banana 2.1 and Grok Imagine 2.0 offline plus synthetic OpenAI SDK loopback (JSON/file-ID references and live qualification remain separate). [Speech synthesis](usage/api-reference.md#speech-synthesis) and [Audio transcription](usage/api-reference.md#audio-transcription) cover OpenAI `gpt-4o-mini-tts`/`gpt-transcribe`, Aliyun and Xiaomi with unified OpenAI formats (bounded FFmpeg normalization) and native/fallback SSE offline plus synthetic SDK loopback. Live Provider audio/image qualification remains separate. |
| Video generation | [OpenRouter Grok Imagine Video Lite and Token Plan Wan/HappyHorse](usage/api-reference.md#video-generation) pass discovery, text submission, status polling and MP4 retrieval through a configured gateway against real Providers for short `480p` landscape clips. Synthetic checks cover Agent isolation, matching job IDs, interrupted delivery, and Token Plan's signed OSS boundary without forwarded credentials. |
| Vision files | The [vision-file profile](usage/api-reference.md#vision-files) passes OpenAI Python SDK create, retrieve after gateway restart, and delete against the configured real Platform binding. Standard JSON image edit consumes the gateway file ID. Synthetic checks cover upload EOF, Agent and target isolation, and uncertain delete reconciliation. Listing, byte retrieval, and multipart Uploads remain unselected for this slice. |
| Decision API | Both [native Python SDK profiles](usage/api-reference.md#decisions) pass discovery and structured three-primitive evaluation against real Providers through the TLS reverse proxy. TypeSafe plain-text Noul passes discovery and evaluation (including default zstd) through the configured gateway against real Gemini and OpenAI. Other cross-family profiles are not qualified. |
| Real services and deployment | Real evidence applies only to the qualified bindings and workflows. Compatible-account failover remains unscheduled; deployment requires separate authorization. |

Accepted losses and service limitations live in [Architecture](architecture/index.md); unresolved qualifications have one home in the [unscheduled issue register](roadmap/unscheduled-issues.md#unscheduled-issues). Do not duplicate those registers here or turn deferred cases into new baseline prerequisites.

## Environment

[flake.nix](../flake.nix) provides the development shells and tool availability checks. `flake.lock` pins Nix inputs; `rust-toolchain.toml` selects Rust and its matching LLVM coverage tools. Use declared tooling rather than host-wide upgrades.

Cargo dependencies are pinned in `Cargo.toml` and `Cargo.lock`. The shared Python environment is owned by `tests/sdk/pyproject.toml`, `tests/sdk/uv.lock` and `tests/sdk/.python-version`; TypeScript SDK probes use `tests/sdk/pi/package-lock.json`. Restore the relevant locked environments before using their consumers. Generated environments and build caches are not hand-maintained sources.

Keep application dependencies, protocol/SDK reference pins and installed Agent versions independent. Check stable release contracts before promoting dependency or source pins, respect upstream constraints, and recharacterize affected client behavior when the installed Agent changes.

## Test layout

| Entry | Responsibility |
|---|---|
| `crates/*/src/**` unit tests | Owner-local product invariants, credentials, routing, delivery and diagnostics |
| `src/bin/upstream/tests.rs` | Diagnostic target/wire contracts and synthetic credential refresh |
| `tests/semantic.rs` → `semantic/` | IR, codecs, lowering, replay and history editing |
| `tests/transport.rs` → `transport/` | SSE framing, preparation and Attempt/delivery lifecycle |
| `tests/credential.rs` → `credential/` | Credential CLI and synthetic authority/store checks |
| `tests/gateway.rs` → `gateway/` | Router, synthetic Providers and isolated binary startup |
| `tests/process.rs` → `process/` | Bounded child I/O, timeouts, cancellation and descendant cleanup |
| `tests/formal/` | Opt-in [TLA+ model checks](#bounded-handoff-check) for competing transitions |
| `tests/sdk_loopback.rs` → `sdk/` | Explicit, serial SDK consumer checks against loopback authorities |
| `tests/clients.rs` → `clients/` | Explicit installed-Agent checks with isolated state |
| `tests/{sdk,clients,gateway}/test_*.py` | SDK/client oracles and OpenAPI schemas |
| `tests/upstream/` | Source/asset provenance, acquisition and extraction checks |

Top-level Rust test files are Cargo integration targets; nested files are registered modules. [Test support](../crates/morphiecore-test-support/) owns generic wire and filesystem fixtures; the [test harness](../crates/morphiecore-test-harness/) owns synthetic gateway composition and workflow fixtures. Keep scenario/API data in `testdata/`; generated output, reports and runtime state stay in ignored `testdata/{generated,reports,dist,runtime}/`.

The synthetic [repair-and-recall corpus](../testdata/repair-and-recall/) supplies coherent multi-turn histories across the selected native APIs. Extend it only for distinct product invariants, using independent expectations rather than encoder dumps.

## Upstream test sources

[sources.lock.json](../tests/upstream/sources.lock.json) identifies immutable upstream sources; [assets.lock.json](../tests/upstream/assets.lock.json) identifies the reviewed, vendored subset. Ordinary regression uses local assets without network access. Missing files, digest drift, ambiguous extraction and source/asset disagreement fail visibly.

Preserve imported bytes, licenses, source paths and declared framing adaptations. The [fixture adapter](../crates/morphiecore-test-harness/src/upstream_assets.rs) exposes the vendored inputs declared in [assets.lock.json](../tests/upstream/assets.lock.json). Do not regenerate expected output from a MorphieCore encoder or execute downloaded source during acquisition.

Use raw fixtures through MorphieCore codecs and actual SDK consumers receiving gateway output and constructing continuation independently. Keep wire-to-IR and IR-to-wire expectations independent. Distinguish official protocol contracts, Provider dialects, SDK conveniences and gateway policy.

### Source links and updates

- Resolve stable releases to immutable revisions, with package-specific tags for monorepos. Label unreleased snapshots explicitly.
- Preserve repository, revision, package, path, license, digest and extraction provenance in the source/asset locks. Research notes retain their source dates.
- Review changed types, request builders, reducers, migration notes and fixtures before promoting a baseline. Candidate discovery does not update pins or activate APIs.
- Inspect external test assumptions before reuse. Adapt differences without weakening gateway bounds, strict known-field validation, replay isolation or terminal honesty. Keep fetched inputs free of credentials and private payloads.

## Verification gates

Use focused checks while iterating and the required baseline before publishing an implementation slice. SDK, installed-client, real Provider and deployment checks keep their own boundaries. Select affected gates from the roadmap rather than repeating a full client/model/protocol cross-product.

### Offline baseline

The baseline includes Rust tests, strict all-target linting, formatting, production library/binary compilation, pinned-asset integrity, upstream extraction tests and the [documentation gate](#documentation-checks). Use locked dependencies and offline execution in the project environment. Discover the SDK-oracle, client-oracle and OpenAPI Python suites separately when affected.

All baseline inputs and authorities are synthetic. Credential/auth isolation, trusted origins, strict JSON, resource bounds, cancellation/release, replay isolation and honest terminal reporting remain required assertions.

### Bounded handoff check

The [Handoff model](../tests/formal/handoff/Handoff.tla) checks queueing and accepting one success frame against one worker cancellation in [body.rs](../crates/morphiecore-gateway/src/body.rs). Publication is already frozen. Local acknowledgement is not network receipt or [final settlement](architecture/runtime-and-routing.md#streaming-and-delivery). The ordinary build needs no Java.

From the project root, use the dedicated shell and keep TLC state and generated graphs outside the checkout:

```sh
nix develop .#formal --command bash -ec '
  out=$(mktemp -d)
  cp tests/formal/handoff/Handoff.{tla,cfg} "$out/"
  cd "$out"
  tlc -dump dot,actionlabels handoff.dot Handoff.tla
  dot -Tsvg handoff.dot -o handoff.svg
  echo "$out/handoff.svg"
'
```

Check the graph: `Cancel` before `Queue` prevents queueing, `Queue → Cancel → Check` rejects the frame, and `Queue → Check → Ack → Cancel` preserves acceptance. In separate disposable copies, remove the `frame = "Open"` guard from `Queue` or the `reader # "HoldingLock"` guard from `Cancel`. Running `tlc Handoff.tla` must violate `NoDoubleWin` via `Cancel → Queue → Check → Ack` or `Queue → Check → Cancel → Ack`, respectively.

When covered code changes, compare all writers and lock boundaries against the model's sync commit. Run the original model first, update it to match the code, and replay unexpected counterexamples against Rust. Keep feasible failures as regression tests. Advance the sync commit only after checking both winners, the negative control and the corresponding [revocation](../crates/morphiecore-gateway/src/body/tests.rs) and [acceptance](../crates/morphiecore-gateway/src/tests/affinity.rs) tests. A passing model covers only its stated bounds.

The separate [Recovery model](../tests/formal/recovery/Recovery.tla) checks the [same-target retry](architecture/runtime-and-routing.md#bounded-same-target-retry) in [Generation exchange](../crates/morphiecore-gateway/src/generation/exchange.rs). It records the target, publication flag and previous dispatch phase at each send. Time has two regions: before expiry and at or after expiry. Use the same disposable shell procedure with `tests/formal/recovery/Recovery.{tla,cfg}` and `tlc Recovery.tla`. Removing `~published` from `Send` must violate `SerialSameTarget`; removing `~due` from `Ready` must violate `NoLateReadiness`. Rust tests cover timer arbitration, actual request reuse, delayed EOF, trailing failure and cancellation. Neither model checks transport or health settlement.

### SDK loopback gate

Select stateless consumers only while the [stateful freeze](architecture/history-and-replay.md#stateful-history) applies.

Use the existing SDK integration target and locked Python/TypeScript consumers serially against test-owned loopback authorities. Set `MORPHIECORE_SDK_PYTHON` to the absolute path of `tests/sdk/.venv/bin/python` for Python consumers. Check actual decoded results, incremental callbacks, complete returned history and independent next-upstream expectations. Keep API-key and subscription startup construction at the production loader boundary, with synthetic credentials and explicit target contracts.

Binary bodies, multipart inputs and asynchronous job states belong to their operation's tests. Generation round trips do not replace those lifecycle checks.

### Installed-client acceptance

Use the current installed pi/OpenCode/Codex with safe unwrapped launchers, isolated HOME/XDG/session state and bounded child processes. Retain built-in model declarations for default-profile checks; select nondefault profiles explicitly. Do not patch serialized requests or returned history, downgrade clients to source pins, inspect personal configuration or retain historical compatibility branches.

The existing synthetic client drivers own request budgets, timeout/cancellation, scratch state and independent authority oracles. Real Provider workflows follow the [real Provider checks](#real-provider-checks) policy below. Check actual tool execution, final state, continuation and request counts. Recharacterize changed serializers and controls at their affected boundary, using source and test-owned state.

The `codex_*` installed-client gates (`MORPHIECORE_CODEX_BIN`) run `codex exec --json --ephemeral` against synthetic Responses (`gpt-6.2-sol` Code Mode default `functions` namespace replay), Anthropic Messages, and streaming OpenAI Chat targets (with hosted `web_search = "disabled"` and default non-grammar toolsets for cross-protocol routes).

The `pi_gateway_context_discovery` gate (`MORPHIECORE_PI_BIN`) uses the [in-tree Pi package](../clients/pi/README.md) without a `models.json` provider. It checks native Chat, Responses and Messages selection, session context accounting and offline RPC restoration. A discovered Messages model also runs a real Pi read tool and replays signed thinking and tool results through the gateway to a synthetic upstream. This does not qualify live Provider behavior or large-context inference. For the adapter's offline tests set `PI_PACKAGE_DIR` to the installed `@earendil-works/pi-coding-agent` directory with its sibling `pi-ai` package and run `node --test clients/pi/test/discovery.test.mjs`.

The `opencode_gateway_context_discovery` gate (`MORPHIECORE_OPENCODE_BIN`) installs the [Desktop server plugin](../clients/opencode/README.md) into an isolated global config. It exercises the connection form API, model publication, native Messages read tool loop and offline restart. This checks the OpenCode server, not Windows installation or the graphical shell.

### Real Provider checks

Follow [authorization](../AGENTS.md#authorization), using the project loader exclusively.

Select targets and additional requests as needed to complete the task, without repeated approval or a predeclared request budget.

Keep checks direct rather than building bespoke test harnesses, and do not impose fixed token, elapsed-time or request-count budgets unless the user requests them or the check specifically tests those controls (ordinary application and Provider safety limits and cancellation remain intact).

Normal OAuth renewal and credential persistence use the project manager.

Keep retries visible, inspect failures before repeating calls, and report actual request counts.

Use synthetic task content and model-issued call/result identities with untouched returned history. Check the intended client workflow and honest termination. Report only redacted status, counts and error classifications; keep private captures temporary. Remaining real qualification belongs in the roadmap.

### Reverse-proxy delivery gate

The selected [proxy contract](architecture/runtime-and-routing.md#reverse-proxy-delivery) is covered by isolated foreground Nginx and installed-client lifecycle checks. Test-owned configuration and processes exercise content visibility before terminal/EOF, coalescing, cancellation, upstream release and subsequent recovery. Production TLS, networking and deployment remain separately authorized work.

### Documentation checks

From the repository root, run the offline documentation gate:

```sh
nix develop .#docs --offline --command python3 tests/check_docs.py
git diff --check
```

The check uses flake-pinned Pandoc to render GitHub-flavored Markdown. It checks tracked local paths, Markdown anchors, links to public templates in the configuration guide and the dated-notes inventory in the research index. Add new files to Git's index before checking. External links are not fetched. Update incoming links when moving sections or sources; retain accepted contracts, approval boundaries and dates in research notes.

OpenAPI changes also need schema checks against actual routes, authentication and error envelopes. Documentation-only edits do not require Rust or SDK runs.

## Test selection and pruning

Keep a test when it can falsify a product assumption, public protocol contract or concrete external failure risk. A useful counterexample names what a user could lose: authority, data, identity, an explicit guarantee, bounded resources or an honest terminal result.

Delete implementation-derived expectations, trivial accessors/assembly checks, catalog/example snapshots, third-party self-tests and redundant permutations, together with exclusive helpers, fixtures and dependencies. Do not relocate low-value assertions or invent replacements to preserve test counts.

Production-constructed conformance checks select representative wire dialects and distinct tool/history policies, not every catalog member. Common subset-validation matrices run at their shared owner with representative per-protocol wiring checks. SDK parameter checks validate actual MorphieCore output, not mutations that exercise only the SDK's own schemas.

Preserve independent wire-to-IR / IR-to-wire expectations and connected consumer workflows at their responsible boundaries. Use existing property-based machinery for meaningful fragmentation, malformed-input and lifecycle counterexamples; retain minimized reproducers rather than adding a parallel framework.

Run affected gates and reuse valid results. Judge completion by delivered behavior and remaining boundaries, not coverage percentages, test counts or an expanding acceptance archive.
