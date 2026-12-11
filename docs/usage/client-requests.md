# Client Request Guide

This guide covers sending requests to the three primary generation protocols (OpenAI Responses, OpenAI Chat Completions, Anthropic Messages), cache markers, tool calling, media input, stored responses, and cache affinity.

See [Gateway Configuration](gateway-configuration.md) for schemas/keys, [Deployment](deployment.md) for starting the daemon, and [API Reference](api-reference.md) for standalone endpoints and error handling.

## Contents

- [Send a request](#send-a-request)
  - [Responses](#responses)
  - [Chat Completions](#chat-completions)
  - [Messages](#messages)
  - [Shared request rules](#shared-request-rules)
  - [End-user attribution](#end-user-attribution)
  - [Messages profile and cache markers](#messages-profile-and-cache-markers)
  - [Google Interactions](#google-interactions)
  - [Chat custom tools](#chat-custom-tools)
  - [Unsupported controls and delivery](#unsupported-controls-and-delivery)
  - [Image input](#image-input)
- [Stored Responses](#stored-responses)
- [Conversation and cache affinity](#conversation-and-cache-affinity)

## Send a request

Set the SDK `base_url` to `http://127.0.0.1:8080/v1` and `api_key` to the Agent's `key` from [auth.json](gateway-configuration.md#agent-api-keys). Anthropic and Google Interactions (`google-genai`) clients use the bare origin, `http://127.0.0.1:8080`.

Send JSON with `Content-Type: application/json` and exactly one credential header:

- `Authorization: Bearer <key>`,
- `x-api-key: <key>`, or
- `x-goog-api-key: <key>`.

All three forms work at ingress. Repeated headers or multiple forms together are rejected, even if they carry the same token.

### Responses

```json
{"model":"configured-public-model","input":"Reply with exactly pong.","max_output_tokens":64}
```

When an admitted request includes `metadata`, Responses delivery can echo it if the upstream response omits that field. An upstream explicit null or object wins; maps are not merged. This is a request association, not proof of Provider storage or effective configuration. Send it again when needed on a later turn; stored history does not inherit it. See [delivery provenance and precedence](../architecture/adaptation.md#downstream-schema-completion).

Responses requires complete returned standard history and no nonnull `previous_response_id`. Omitted/null/false `store` is stateless; explicit `store:false` is recommended. Google ordinary text/call signatures without a standard carrier reject; see the [field-level reasons](../architecture/history-and-replay.md#stateless-api-boundaries). No replay profile or client-specific extension is offered.

#### Codex CLI

Configure Codex CLI (`0.172.0`+) against MorphieCore's HTTP Responses ingress in `config.toml`:

```toml
model = "configured-public-model"
model_provider = "morphiecore"
web_search = "disabled"

[model_providers.morphiecore]
name = "MorphieCore"
base_url = "http://127.0.0.1:8080/v1"
env_key = "MORPHIECORE_AGENT_KEY"
wire_api = "responses"
supports_websockets = false
```

- `gpt-6.2-sol` (OpenAI Responses / SIWC) supports Code Mode (`exec` inside `namespace: "functions"`), including unqualified historical `custom_tool_call` / `function_call` replay for default `functions` tools.
- Non-OpenAI routes (such as Anthropic Messages and OpenRouter Chat) run default namespaced functions (e.g., `multi_agent_v1`) via reversible namespace aliases (`generation.alias-tool-namespaces.v1`) and grammar-free plain custom-text tools via single-string object wrappers (`generation.wrap-plain-custom-tools.v1`).
- Hosted `web_search`, WebSockets (`supports_websockets = true`), grammar-constrained custom tools (`code_mode` / `apply_patch_freeform` Lark/regex) on non-grammar targets, and multi-part developer messages toward string-only Chat dialects such as Zhipu (`chat_string_instructions`) reject explicitly rather than weakening schemas or instructions.

### Chat Completions

```json
{"model":"configured-public-model","messages":[{"role":"user","content":"Reply with exactly pong."}],"max_completion_tokens":64}
```

For pi's DeepSeek gateway profile, merge the provider entry from
[`pi-deepseek.example.json`](../../config/pi-deepseek.example.json) into test-owned or
operator-managed pi `models.json`. Set the gateway origin and resolve the Agent
key through the client's environment. The explicit client model declaration uses
MorphieCore's public `deepseek-v4.1-flash-1017` ID. The dynamic MorphieCore provider
can instead discover this identity and its route-common capacities automatically.

The declaration carries the native service's sourced context/output maxima and effort levels.
Both `compat.thinkingFormat:"openai"` and `thinkingLevelMap.off:"none"` are
required: pi then sends standard `reasoning_effort:"none"` for off, without
the native `thinking` extension discarded by public Chat intake. DeepSeek's
upstream adapter separately chooses native `max_tokens`. Workstation extensions
that generate model declarations should apply the same profile; installing or
activating such an extension remains an operator action.

For required-history tool calls through Standard Chat, explicitly select thinking
off in pi (`--thinking off`). Loading the profile alone does not change pi's default
thinking level. Active/default thinking returns `reasoning_history_required`;
MorphieCore does not switch it off on the runtime's behalf.

### Messages

Send exactly one `anthropic-version: 2023-06-01` or `anthropic-version: 2026-10-21` header.

Both use the current body grammar.

Missing, duplicate, combined and unsupported versions, as well as `anthropic-user-profile-id` and `anthropic-workspace-id` headers, return 400 before body collection.

`anthropic-beta` headers are ignored; supported body fields and trusted upstream beta selection remain independent.

Legacy `temperature`/`top_p` values in `[0,1]` and mathematically integral `top_k` in `[0,18446744073709551615]` are validated exactly, then omitted with named evidence.

Equivalent decimal/exponent spellings such as `top_k:1.0` and `top_k:1e0` are accepted; no floating-point rounding can admit an out-of-range value.

Null sampling defaults normalize without a loss receipt; malformed values still reject.

Completed thinking history must retain its nonempty native signature, and redacted thinking must retain its opaque data. Bare or damaged continuation cannot be authorized by deleting it; the gateway requires its existing issuer-bound envelope. A completed empty signature rejects. The historical cross-protocol unsigned [delivery projection](../architecture/provider-dialects.md#response-rules) is not a supported standard Messages continuation path; do not submit it as signed history, invent a signature or replace it with answer text.

Current installed pi and OpenCode Messages defaults need no version/beta header overrides. The isolated Go/Haiku gates preserve built-in model metadata and default thinking, changing only the test endpoint/key and operational output cap. They exercise actual read execution and signed-history continuation; see [verification](../development.md#installed-client-acceptance). `allowEmptySignature:true` does not establish a valid loop; return genuinely signed native history.

```json
{"model":"configured-public-model","messages":[{"role":"user","content":"Reply with exactly pong."}],"max_tokens":64}
```

### Shared request rules

Use `"stream": true` for SSE. Send the full history each turn; [stored Responses](#stored-responses) remains experimental and disabled. Chat Completions and Messages remain full-history APIs.

Instruction content is plain text only: request-wide instructions, Messages `system`, instruction text in mid-conversation Messages system messages, and Chat/Responses system or developer messages cannot contain images, audio, video or files. Media-bearing instructions reject at decoding rather than being dropped or moved to a user message. The same restriction applies to reported instruction echoes from an upstream.

Later system or developer instructions keep their position. Chat and Responses targets carry them natively; Messages uses mid-conversation system messages subject to native placement rules; Google targets reject them.

Standard Chat has no private reasoning/replay carrier.

Uncarried reasoning owners are omitted from JSON, SSE and retained history under the [selected delivery rule](../architecture/history-and-replay.md#standard-chat-reasoning); visible text, tools, usage and source observations are preserved.

Standard `reasoning_effort` controls computation, not reasoning-text visibility; usage reasoning counters do not imply readable output.

Unregistered Client fields are discarded without IR retention under the [semantic boundary](../architecture/adaptation.md#field-handling).

Public Chat does not activate private `enable_thinking`/`thinking_budget`/`top_k`; malformed known fields still reject.

Return standard Responses reasoning and Messages thinking/redacted-thinking carriers unchanged. Chat has no private reasoning-history transport. Provider-specific fields are handled only at the trusted upstream boundary.

When changing protocols or Providers, reasoning history may be omitted even if the model name stays the same; ordinary text and tool/result relationships remain intact.

Changing only models within one trusted Chat/Responses service source preserves carriable native OpenAI reasoning for upstream validation.

This does not promise cross-model reuse, widen compaction compatibility or trigger an automatic retry on rejection.

Do not convert discarded reasoning into assistant answer text.

See the [cross-source history contract](../architecture/history-and-replay.md#cross-protocol-and-cross-provider-history), including handling of older model-scoped reasoning envelopes.

Assessed Bailian Responses candidates keep summary-only history and apply `responses.transfer-visible-history.v1` to reasoning owners without a target carrier. This candidate-side projection preserves visible history and tool links without turning reasoning into assistant text. Explicit historical read intent cannot be fulfilled by omission; unassessed bindings retain their prior behavior.

Bailian Responses request controls use the selected [presentation/continuity policy](../architecture/adaptation.md#clientir-projection-principles): summary `auto` resolves to the native default; explicit `concise`/`detailed` and encrypted include take named omissions where no carrier exists. An admitted explicit thinking-off request needs no encrypted-include loss receipt.

DashScope and TokenPlan share the [verified-only function-strictness policy](../architecture/provider-dialects.md#shared-aliyun-billing-dialect) on Chat and Responses.

Unverified model/API pairs accept `strict:true` as best-effort under `bailian.relax-function-strictness.v1`, retaining the supplied schema unchanged.

The current verified set is empty, so neither plan promises strict-function enforcement.

Validate arguments before tool execution.

Structured-text `strict`, required selection, seriality and thinking controls remain independent.

Other Providers retain ordinary strict admission and conditional-default handling.

Standard Chat tool requests with active/default thinking reject on declared `required_with_tools` bindings before dispatch.

The gateway never disables thinking or clears effort/budget to make them work.

If this blocks route planning, HTTP 400 returns `reasoning_history_required`; the runtime may explicitly submit `reasoning_effort:"none"` or choose a compatible model/API.

Targets without a thinking-off carrier still reject an explicit off request.

Unassessed history contracts delegate available standard history to upstream validation.

See the [binding-history contract](../architecture/history-and-replay.md#binding-reasoning-history-contract).

Responses Client-history `output_text` may omit an empty `annotations` collection under the selected [L2 compatibility rule](../architecture/adaptation.md#semantic-equivalence-compatibility); explicit arrays are preserved and malformed values, including null, reject.

Complete output-message history still needs its `type`, `id`, `role`, `content` and `status`; those fields are not inferred.

Upstream response/event snapshots require the official annotations array.

Official assistant string shorthand remains valid.

SDK-derived `parsed`/`parsed_arguments` and Chat response-only annotations are unregistered Client fields: ignored, never authoritative over raw text/arguments.

Chat audio history is an `id` reference, not a generated-audio response object.

Standard input rejects nonstandard video content discriminators; declaring Provider dialects retain their separate carriers.

Chat accepts the deprecated `max_tokens` as the output cap, but not together with `max_completion_tokens`.

An absent or null cap remains unspecified at Chat intake; bootstrap imposes no global default or token ceiling.

Messages targets fill absence only from their configured `default_output_tokens`, without a loss receipt; without one they reject.

Native Messages intake still requires a positive `max_tokens`.

Targets without ceiling carriers omit caps under named rules, while known model maxima clamp excessive caps.

Chat and Responses codecs carry `verbosity`; native Messages and Google projections use selected, recorded omission rules.

A codec carrier does not establish model-effective support.

Chat `stop` and Messages `stop_sequences` decode into ordered stop controls; an explicit stop still rejects on a target without its carrier.

### End-user attribution

OpenAI Chat/Responses accept independent `safety_identifier` (up to 128 characters) and deprecated `user` (up to 256); native Messages accepts `metadata.user_id` (up to 512). Native OpenAI paths, including Chat↔Responses, retain both fields independently. They never automatically modernize `user` into safety/cache fields.

Cross-protocol targets with one attribution carrier prefer an explicit safety identifier, otherwise general user attribution. Messages uses `metadata.user_id`; OpenAI uses `safety_identifier`, not legacy `user`; no Interactions label carrier is selected.

Documented null defaults normalize to absence; an explicit empty string remains explicit and prevents fallback. Native field bounds remain strict; for example, a 129-character native Messages ID cannot project to OpenAI's 128-character safety carrier. No projection truncates, lowercases or hashes attribution.

`prompt_cache_key` remains independent. A projection can lose identity under `generation.omit-identity-hints.v1` and separately lose OpenAI legacy `user` cache bucketing under `cache.omit-legacy-user-bucketing.v1`; neither receipt includes identifier values. No identity is derived from credentials, prompts or conversation IDs. See the [attribution contract](../architecture/adaptation.md#end-user-attribution).

### Messages profile and cache markers

In root and by-value ordinary tool definitions, `eager_input_streaming: null` or omission keeps the target default; explicit `false` disables eager input and remains distinct from omission. Tool and supported content-wrapper `cache_control: null` or omission creates no breakpoint. These defaults do not enable new beta headers or relax strict validation of other known fields: supplied `tool_result.is_error`, `tool_choice.disable_parallel_tool_use` and `output_config.effort`/`format` nulls reject.

On native Messages candidates, tool definitions, system blocks and supported conversation blocks retain their own supported cache markers, including a `tool_result` wrapper.

`{"type":"ephemeral"}` and explicit `ttl:"5m"` mean five minutes; `ttl:"1h"` means one hour.

At most four explicit breakpoints are allowed, ordered with longer TTLs before shorter ones.

Native projection does not move markers, shorten TTLs or add an automatic policy beside explicit markers.

Marker-free Go/Haiku requests retain the existing automatic five-minute default.

Other candidates omit cache controls without carriers under named rules at their original owners; see [owner-local omission](../architecture/provider-dialects.md#owner-local-cache-admission) and [automatic policy](../architecture/provider-dialects.md#caller-selected-automatic-cache-admission).

Cache hits and deployed proxy TTL behavior are not certified by admission.

Public Messages intake accepts ordered `tool_addition`/`tool_removal` blocks only in valid mid-conversation system positions. Additions carry a declared reference or an inline function definition; removals carry a reference. Candidate dispositions retain native changes, collapse them under the existing named rule where admitted, or reject history whose model-visible examples cannot survive collapse. Known tool names, schemas, cache conflicts, call/result links and resource bounds remain strict.

System messages may set `"output_config":{"effort":"medium"}` with empty or omitted content.

Keep root effort unchanged and replay historical markers in their original positions.

A marker after new user input selects that reply; a marker after tool-result-only feedback waits for the next new-input turn.

Native candidates preserve system boundaries; other candidates use the [ordered effort projection contract](../architecture/adaptation.md#ordered-effort-projection).

Local controls on user/assistant messages, null local configuration/effort, local format/task budgets and `clear_at` remain unsupported.

Adaptive `thinking.block_binding` accepts `null`/`{}` exactly and omits `prefix_mismatch_behavior:"drop_block"` under `messages.omit-block-binding.v1`; this never bypasses gateway signature/origin or historical-prefix checks. Explicit `"error"` rejects because public intake cannot promise that enforcement.

### Google Interactions

Configure `google-genai` against the gateway origin (`http://127.0.0.1:8080`), which targets `/v1beta/interactions` by default using `x-goog-api-key`:

```json
{
  "model": "configured-public-model",
  "input": [{"type": "user_input", "content": [{"type": "text", "text": "Reply with pong."}]}],
  "store": false
}
```

- **Inputs & replay:** Accepts string input, a single content part, an array of content parts (`text`, `image`, `audio`, `video`, `document`), or an array of Interactions steps (`user_input`, `model_output`, `thought`, `function_call`, `function_result`). `thought` `summary` and MorphieCore-sealed `mc1.` `signature` values round-trip cleanly; unsealed foreign signatures reject without fabricated replay metadata.
- **Generation controls:** Supports `system_instruction`, function `tools`, `generation_config` (`temperature`, `top_p`, `seed`, `stop_sequences`, `max_output_tokens`, `thinking_level`, `thinking_summaries`, `tool_choice` including `"validated"` and `allowed_tools`), `response_format` (`type: "text"` with `text/plain` or `application/json` + optional JSON Schema), `labels`, `service_tier` (`standard`, `flex`, `priority`), `response_modalities: ["text"]`, and SSE (`interaction.created`, `step.{start,delta,stop}`, `interaction.completed`).
- **Pre-dispatch rejections:** `store: true`, `background: true`, non-null `previous_interaction_id`, non-null `continuation_token`, and `/v1beta/interactions/{id}` or `/cancel` return `400 stateful_api_disabled` after auth. Hosted tools (`google_search`, `code_execution`, `url_context`, `file_search`, `google_maps`, `computer_use`, `mcp_server`, `retrieval`), managed `agent`/`agent_config`/`max_total_tokens`, `environment`, `webhook_config`, `cached_content`, non-empty `safety_settings`, `service_tier: "deferred"`, and non-text output modalities/media configs reject with `400 invalid_request`.

### Chat custom tools

For custom-capable targets, Chat JSON uses `{"type":"custom","custom":{"name":"sql","format":{"type":"text"}}}` (or `"format":{"type":"grammar","grammar":{"syntax":"regex","definition":"SELECT [0-9]+"}}`) definitions and `{"type":"custom","custom":{"name":"sql"}}` choices. Calls retain raw `custom.input`; return their ID through an ordinary `role:"tool"` message immediately after its preceding typed call ID.

Official Chat SSE sources disagree on incremental custom-tool deltas (Node defines custom-call deltas while inspected Python types/reference remain function-only), so Chat streaming that permits custom tool output rejects before dispatch; use an admitted Responses stream instead, or constrain tool choice away from custom output.

### Unsupported controls and delivery

Following the [Client semantic boundary](../architecture/adaptation.md#field-handling):
- **Unknown extension fields** in client requests are silently ignored without entering semantic IR or forwarding to Providers.
- **Known controls** follow candidate-local [conversion rules](../architecture/adaptation.md#conversion-ladder); unscheduled capabilities still reject at intake with HTTP 400. Key examples:
  - Chat: `store: true`, `moderation`, `function_call`, `web_search_options`.
  - Messages: non-null `clear_at`, `container`, non-empty `mcp_servers` (`[]` is admitted as absent), `context_management`, `compaction`, `inference_geo`, `speed`, `fallbacks`, `fallback_credit_token`, `diagnostics`, and present `output_config.task_budget`.
- **Malformed fields** (e.g. invalid types or null values where non-null is required) reject immediately.
- **Tool results:** Results associate with their calls by call ID; grouped calls followed by their results are accepted without reordering ([association contract](../architecture/adaptation.md#tool-result-association)). Messages keeps its official rule that results appear in the user message immediately after the calls. In manual thinking mode, forced tool choice is rejected.

### Image input

Select an activated public model that admits image input. A tool-result image also needs a representable tool-media carrier on the selected upstream.

| Client protocol | User image | Tool-result image |
|---|---|---|
| Chat Completions | `image_url` | No tool-message carrier; clients may send a separate user image themselves |
| Responses | `input_image` | `function_call_output.output` array |
| Messages | `image` with a base64 or URL source | `tool_result.content` array |
| Interactions | `image` with inline `data` or `uri` | `function_result.result` array |

Responses tool images require a Responses or native upstream carrier. All Generation client protocols use the model's configured candidates, so a tool image still fails on a Chat upstream. The gateway does not move tool media to another role, because standard Chat has no tool-media carrier.

For an inline Responses image, replace `<base64-image>` with valid base64 for the declared image type:

```json
{
  "model": "configured-public-model",
  "input": [{
    "role": "user",
    "content": [
      {"type": "input_text", "text": "Describe this image briefly."},
      {"type": "input_image", "image_url": "data:image/png;base64,<base64-image>", "detail": "auto"}
    ]
  }],
  "max_output_tokens": 256
}
```

For a tool image, append a `function_call_output` with the returned `call_id` and an `output` array containing `input_image`. Return the complete earlier history, including reported thinking and opaque replay values. Do not fabricate a tool call to substitute for model-issued history.

Image sources stay inert: the gateway does not fetch URLs, decode pixels, resize or transcode conversational images, and rejects Provider file references (including Google Files API URLs).

The example's `detail:"auto"` selects the chosen model's default image processing: exact carriers preserve it, while native Google, Messages and other supported image targets without a `detail` field normalize to native default under `generation.image-auto-as-native-default.v1` (L2, no loss receipt) while keeping bytes/URLs and placement intact. Explicitly omitted `detail` stays omitted in source IR; `low`/`high`/`original` retain their exact carriers or selected omission rules (`generation.omit-image-detail.v1`).

See [Media](../architecture/adaptation.md#media), [IR resource budgets](../../crates/morphiecore-semantic/src/task/generation/resources/mod.rs) and [Messages media limits](../../crates/morphiecore-protocol/src/anthropic/messages/media.rs).

## Stored Responses

Stateful upstream/downstream APIs are experimental and disabled until explicit user activation. They are excluded from current model-adaptation and repair acceptance; see the [stateful boundary](../architecture/history-and-replay.md#stateful-history).

- Send complete `input` history, including returned standard owners and tool results. Omitted/null/false `store` is stateless; explicit `store:false` is recommended.
- `store:true` and every nonnull `previous_response_id` return HTTP 400 with `stateful_api_disabled` before history access or upstream dispatch, even when combined with `store:false`.
- Authenticated retrieval, deletion and input listing below return the same 400 disabled error. Missing authentication returns 401 first; no stored ID or history budget enables these operations.

| Disabled operation | Behavior |
|---|---|
| `GET /v1/responses/{response_id}` | Reject without retrieving a snapshot |
| `DELETE /v1/responses/{response_id}` | Reject without deleting a snapshot |
| `GET /v1/responses/{response_id}/input_items` | Reject without resolving or listing history |
| `GET /v1beta/interactions/{id}` | Reject without retrieving an interaction |
| `DELETE /v1beta/interactions/{id}` | Reject without deleting an interaction |
| `POST /v1beta/interactions/{id}/cancel` | Reject without cancelling a background interaction |

Google ordinary text/call signatures without a lawful standard carrier still reject. Experimental storage cannot rescue them; do not delete signatures, invent a replay field or promote them to reasoning. Native reasoning carriers and advisory conversation/cache affinity retain their separate contracts.

## Conversation and cache affinity

Use `X-MorphieCore-Conversation-Id` for one logical conversation. Keep it stable across turns and model changes. Use a new ID for a new conversation.

The ID must be 1–256 visible ASCII characters, without commas, in one header. If it is absent, ingress checks these agent headers in order:

1. opencode: `X-Session-Id`
2. `session_id`
3. pi Responses / Codex: `session-id`
4. pi Chat/Messages: `x-session-affinity`
5. OpenCode native affinity: `x-opencode-session`
6. OpenCode native identity: `x-opencode-session-id`

For pi's ordinary API-key Chat and Messages integrations, enable `compat.sendSessionAffinityHeaders: true`; automatic session headers also require `cacheRetention` other than `none`. Responses normally sends `session-id` without that compatibility flag. Native OpenCode affinity takes precedence over its session identity because child/forked sessions can intentionally share an affinity. An invalid selected header rejects rather than falling through. `x-client-request-id` is not a conversation source.

This ID groups routing and cache affinity; it does not store history. Body `session_id` is not a standard downstream conversation carrier and is discarded as an unknown extension. Standard `prompt_cache_key` is a separate cache-grouping intent. Without a declared conversation, the optional prefix index offers best-effort cache reuse, not executor affinity or replay permission. [Upstream session projection](../architecture/runtime-and-routing.md#upstream-session-projection) owns SIWC, Go and OpenRouter carrier selection; clients need not send Provider-specific headers.

