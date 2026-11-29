# Multimodal Media Proposals

This document covers only **unselected** future media extensions beyond the delivered [static Images](../architecture/adaptation.md#native-static-images), Speech, Transcription and [text-to-video](../usage/api-reference.md#video-generation) operations.

See [Proposals Framework](index.md) for shared boundaries and [Roadmap](../roadmap/index.md#stage-4-pending-scope) for Stage 4 scheduling and exit gates.

## Contents

- [Unselected Audio extensions](#unselected-audio-extensions)
  - [Audio translation](#audio-translation)
  - [Streaming and diarized audio](#streaming-and-diarized-audio)
  - [Optional Chat-carried native streaming](#optional-chat-carried-native-streaming)
- [Unselected Image extensions](#unselected-image-extensions)
  - [Masked editing, spooling, and native ratio controls](#masked-editing-spooling-and-native-ratio-controls)
  - [Image streaming lifecycle](#image-streaming-lifecycle)
  - [Image design review](#image-design-review)
- [Video API and implementation](#video-api-and-implementation)

## Unselected Audio extensions

Basic synchronous and chunked-SSE Speech (`POST /v1/audio/speech`) and Transcription (`POST /v1/audio/transcriptions` with `delivery.ffmpeg` normalization) are implemented in [API Reference](../usage/api-reference.md). The following extensions remain unselected proposals:

### Audio translation

If reopened beyond its deferred status, model `Translate` as a distinct operation variant rather than reusing `Transcribe` output encoding or chaining transcription + generation. Do not invent arbitrary target-language parameters over English-only translation contracts without pinned source support.

### Streaming and diarized audio

- **Progressive non-SSE Speech:** Avoid buffering entire binary streams when streaming upstream delivery is selected; keep audio encoding separate from transport framing.
- **Diarized / subtitle / timestamped ASR streams:** Require real upstream timing/speaker evidence rather than synthesizing timestamps from plain text; distinguish diarization/chunking controls from output formats.
- **Custom voice creation and consent:** Model voice cloning/design (`VoiceDesign`/`VoiceClone`) as separate resource operations with explicit authorization rather than overloading `SpeechSynthesis` fields.

### Optional Chat-carried native streaming

Chat-carried audio (such as MiMo audio codecs) currently adapts statically. Adding native upstream audio/text delta streaming requires task-specific delta mapping with cancellation and EOF verification rather than presenting post-buffer chunking as progressive upstream streaming.

## Unselected Image extensions

Static OpenAI Generate/Edit (`png`/`jpeg`/`webp` + `output_compression` via `delivery.ffmpeg`, `n = 1` on Gemini/Grok and `1..=6` on Qwen, completed-only static SSE, and GPT Image masks/`partial_images`) are implemented in [Native static images](../architecture/adaptation.md#native-static-images). The following extensions remain unselected:

### Masked editing, spooling, and native ratio controls

- **Larger direct uploads or further references:** Direct multipart edit retains its 8 MiB limit. Beyond the [selected vision-file consumer](../usage/api-reference.md#vision-files), larger spools or new reference carriers need explicit content identity, bounds, and cleanup outside IR.
- **Masked Edit & native controls on static targets:** Keep `mask` bound strictly to source index zero; do not map exact pixel `size` to native aspect-ratio/resolution tiers (expose separate typed controls if selected).

### Image streaming lifecycle

Any future native preview streaming beyond GPT Image requires task-specific `Preview { output_slot, preview_index, artifact, event_time, reported_settings }` and `Completed` events without inventing missing previews, mutating preview counts, forwarding URLs via server-side downloads, or treating `created_at` as static image creation time. Preview publication forbids replay.

### Image design review

| Decision | Unselected extension choices | Blocks |
|---|---|---|
| Additional native static controls & reports | Separate typed aspect-ratio/resolution-tier fields and per-artifact reports on non-GPT targets | Does not block static Generate/Edit |
| Larger direct uploads / further file-ID Edit profiles | External content spooling ownership and target-scoped resolution beyond the existing vision-file binding | The requested extension only |
| Non-GPT preview streaming | Task-local preview bounds (`0..=3`), slot association, and EOF-gated final usage | Non-GPT preview SSE |

## Video API and implementation

The [standalone text-to-video profiles](../usage/api-reference.md#video-generation) are delivered through OpenRouter and Alibaba Token Plan. Further providers, reference inputs, video editing and extension, durable jobs, callbacks and new artifact carriers are unselected. Direct [xAI video](https://docs.x.ai/developers/rest-api-reference/inference/videos.md) documents API-key authentication, not access with the existing Grok OAuth binding. [OpenAI Videos](https://developers.openai.com/api/docs/guides/video-generation) is shut down; do not use it as the public compatibility baseline.

Keep conversational video content separate from standalone jobs. Qualify each new provider's submission identity, status authority, cancellation and artifact access before admitting it. A native callback or artifact URL does not authorize the gateway to contact arbitrary destinations.
