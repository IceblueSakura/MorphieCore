# Gateway Deployment and Operations

This guide covers starting the gateway daemon, building and deploying binary-only SSH releases, fronting the loopback listener with Nginx, and inspecting local diagnostics.

See [Gateway Configuration](gateway-configuration.md) for JSON configuration schemas and templates, [Credentials and Diagnostics](credentials-and-diagnostics.md) for credential provisioning, and [Architecture Runtime](../architecture/runtime-and-routing.md) for delivery and cancellation contracts.

## Contents

- [Start the gateway](#start-the-gateway)
  - [Binary-only SSH releases](#binary-only-ssh-releases)
- [Reverse-proxy deployment](#reverse-proxy-deployment)
- [Local diagnostics](#local-diagnostics)
  - [Inspect a request timeline](#inspect-a-request-timeline)

## Start the gateway

```sh
cargo run --locked --offline --bin morphiecore -- --config "$ROOT/gateway.json"
```

Override paths or proxy when needed:

`--credentials-dir` overrides the service file's `credentials_dir`; when both are omitted, changing `--config` does not relocate the default credential store. The credential CLI's `--store` selects only its credential directory. Legacy configuration is not searched or migrated.

```sh
cargo run --locked --offline --bin morphiecore -- \
  --credentials-dir /path/to/store \
  --config /path/to/gateway.json \
  --proxy http://127.0.0.1:7890
```

Proxy precedence is CLI → config → environment proxy settings. A failing explicit proxy does not fall back to a direct connection.

All three executables (`morphiecore`, `morphiecore-auth`, `morphiecore-upstream`) use the HTTP client's system/environment proxy defaults when no explicit proxy is selected. On Linux this includes `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` and their lowercase forms. Auth and upstream have no service configuration layer, so their precedence is CLI → system/environment. No proxy values or authentication are printed.

Ctrl-C shuts down the listener and cancels in-flight upstream work.

For Rust embedding, `Gateway::new` takes a compiled topology and one `TaskEntries` value with separate Generation, Images, Speech, Transcription, Embeddings, Video and Decision lists. Empty lists activate nothing. Credentials and limits remain explicit; the embedded constructor does not opt into environment proxies. Each Generation entry names one client protocol (Chat, Responses or Messages); file-configured Generation models expose all three. Decision activation remains task-local in both the [service configuration](gateway-configuration.md#decision-models) and [embedding entries](../../crates/morphiecore-gateway/src/startup/entries.rs).

### Binary-only SSH releases

Build on a Linux workstation with the same CPU architecture as the server:

```sh
nix develop .#release --command cargo build --release --bins --locked --offline
```

The Linux-only `release` shell uses the pinned Rust toolchain and musl compiler. On x86_64, outputs are in `target/x86_64-unknown-linux-musl/release/`; on aarch64, use `target/aarch64-unknown-linux-musl/release/`. These static executables need no remote Nix store, Cargo, compiler or source checkout. Ordinary `target/release/` binaries built in the development shell retain Nix runtime dependencies and are not standalone deployment artifacts. Nix may fetch the pinned build environment before the offline Cargo build.

Keep private configuration and credentials outside release directories. For an existing user service, inspect `systemctl --user show morphiecore.service -p ExecStart -p WorkingDirectory -p DropInPaths` before changing paths. Preserve its configuration path, credential overrides, proxy settings and lifecycle controls. For example, put a final override at `~/.config/systemd/user/morphiecore.service.d/30-binary-release.conf`:

```ini
[Service]
WorkingDirectory=%h/.local/lib/morphiecore
ExecStart=
ExecStart=%h/.local/lib/morphiecore/current/morphiecore
```

Omitting `--config` selects `$HOME/.local/share/morphiecore/gateway.json`, whose `accounts_file` and `credentials_dir` resolve inside that same directory. The CLIs share those defaults, so `morphiecore-auth` needs no path flags there; pass `--config`, `--accounts` and `--store` only for non-default installations.

After an authorized unit change, run `systemctl --user daemon-reload`. For noninteractive SSH, set `XDG_RUNTIME_DIR=/run/user/$(id -u)` when the login environment does not provide it.

From the local repository root, use Bash to upload only the three executables into a fresh release directory and compare transfer checksums:

```bash
set -euo pipefail
: "${HOST:?Set HOST to the target SSH host or alias}"
OUT=target/x86_64-unknown-linux-musl/release
RELEASE="$(git rev-parse --short=12 HEAD)-$(date -u +%Y%m%dT%H%M%SZ)"
REMOTE_DIR=".local/lib/morphiecore/releases/$RELEASE"
BINS=(morphiecore morphiecore-auth morphiecore-upstream)

ssh "$HOST" "test ! -e '$REMOTE_DIR' && install -d -m 700 '$REMOTE_DIR'"
scp "${BINS[@]/#/$OUT/}" "$HOST:$REMOTE_DIR/"
diff <(cd "$OUT" && sha256sum "${BINS[@]}") \
     <(ssh "$HOST" "cd '$REMOTE_DIR' && sha256sum ${BINS[*]}")
```

After deployment authorization, validate through the production loader, atomically switch the release symlink and restart immediately. This uses the configuration path above; adjust it with the unit for other installations.

```bash
ssh "$HOST" bash -s -- "$RELEASE" <<'REMOTE'
set -euo pipefail
export XDG_RUNTIME_DIR="/run/user/$(id -u)"
cd "$HOME/.local/lib/morphiecore"
release="releases/$1"
chmod 755 "$release"/morphiecore{,-auth,-upstream}
"$release/morphiecore" --validate
ln -s "$release" current.next
mv -Tf current.next current
mkdir -p "$HOME/.local/bin"
for bin in morphiecore morphiecore-auth morphiecore-upstream; do
    ln -sfn "../lib/morphiecore/current/$bin" "$HOME/.local/bin/$bin"
done
systemctl --user restart morphiecore.service
systemctl --user is-active --quiet morphiecore.service
REMOTE
```

Check the running process's executable, loopback listener and authenticated client behavior before removing an older release. Rollback selects a retained release with the same atomic symlink switch and restarts the service. Never copy over a running executable in place.

Initial migration may remove the former source/build directory only after successful activation and confirmation that configuration, credentials and service paths are independent of it. Former Nix builds can also leave project source copies in the store; identify those copies and remove only those paths with `nix-store --delete` after releasing their project-owned GC roots. Do not synchronize the checkout, use a broad `rsync --delete` against application state or run global garbage collection for this cleanup.

## Reverse-proxy deployment

Keep MorphieCore on loopback. A separately managed Nginx may expose the standard APIs over TLS; this is deployment guidance, not permission to publish a listener. The [delivery contract](../architecture/runtime-and-routing.md#reverse-proxy-delivery) owns cancellation, publication and trust boundaries.

Copy [`nginx.example.conf`](../../config/nginx.example.conf) to deployment storage and include it from Nginx's `http {}` context, not inside another `server {}`. Replace the `.invalid` domain and certificate paths. It forwards `/v1/` and `/typesafe/v1/` to the service template's `127.0.0.1:8080`; change both sides together when moving that listener.

The template includes example limits of 16 concurrent requests per IP and 32 for the virtual host. Review these for shared NATs and capacity; they are pre-authentication resource guards, not Agent quotas. Create its body-temporary directory with private service ownership on space-bounded storage, and protect access/error logs. The access format omits identifying headers, URLs and bodies; inherited Nginx error logs can still contain request URLs and must not be published. Do not enable debug logging for production traffic.

The active HTTP/2 directive requires a suitable module and Nginx 1.25.1 or newer. HTTP/3 is a commented opt-in after build/client/UDP verification, not an enabled default. Do not deploy the template unchanged or assume it provisions certificates, filesystem quotas or a firewall.

- **Compression:** Nginx owns response compression; clearing the backend `Accept-Encoding` does not clear the client's negotiation with Nginx. Start with gzip, measure incremental output, and only add br/zstd modules after client/build verification. SSE has no fixed `Content-Length`, so `gzip_min_length` is not an event-size threshold. Do not add `no-transform` while selecting proxy compression.
- **Buffering:** `proxy_buffering off` controls responses. MorphieCore also sends `X-Accel-Buffering: no`, which Nginx normally consumes rather than forwarding. Upload buffering remains on: the gateway's default 60-second body-collection deadline then applies to the local backend transfer, not the preceding wireless upload. Nginx may spool full histories to temporary files and receives them before gateway authentication; limit that pre-authentication resource exposure separately. If spooling is forbidden, review gateway ingress bounds before disabling request buffering.
- **Identity:** preserve `Authorization` or `x-api-key`, Messages version/beta headers and session carriers. Do not insert a shared key or accept a forwarded Agent identity. `underscores_in_headers on` preserves `session_id`; check the effective/default virtual-server settings when sharing listeners.
- **Deadlines:** the read/write timeouts above bound gaps between operations, not whole-request duration. Coordinate them with Agent idle timeouts and the gateway's finite exchange deadline. Longer proxy timeouts cannot override an earlier client cancellation; do not disable cancellation or invent heartbeat content.
- **Protocol versions:** the frontend may negotiate HTTP/2 or HTTP/3 independently of the HTTP/1.1 backend. Current Agent libraries must actually use them; an `Alt-Svc` advertisement or browser test is not evidence. Do not use replayable TLS early data for generation POSTs without a separately selected replay-safety contract.
- **Reporting:** record only bounded protocol/encoding, status, size and timing fields, not credentials, bodies, session IDs or raw URLs. `$gzip_ratio`, `$request_length` and `$body_bytes_sent` help compare configurations but do not count all TLS/TCP overhead or retransmissions. Backend handoff is not final Agent receipt.

Nginx references: [proxy controls](https://nginx.org/en/docs/http/ngx_http_proxy_module.html), [gzip](https://nginx.org/en/docs/http/ngx_http_gzip_module.html), [request limits and headers](https://nginx.org/en/docs/http/ngx_http_core_module.html). Run `nginx -t` against the actual deployment configuration and use the separate [proxy delivery gate](../development.md#reverse-proxy-delivery-gate) before claiming client acceptance. That gate does not deploy Nginx or certify TLS, HTTP/2/3, radio loss or request compression.

## Local diagnostics

Enable [`diagnostics.log_file`](gateway-configuration.md#failure-diagnostics) and pre-create its parent directory as the gateway user with mode `0700` (or a private ACL on non-Unix hosts). The gateway is the only writer; Unix files are created with mode `0600`. It opens the file in append mode and does not rotate, prune or `fsync` it. To archive a file, stop the gateway, move the file aside, then restart so it opens the new path. Moving or removing an open file does not make the gateway reopen it. Monitor disk space; a write error disables logging until restart, not request handling. After an unclean stop, archive a file with an incomplete final line instead of appending to that partial record.

Each line is a JSON object with `kind` (`event`, `milestone`, or `span`), `name`, `level`, epoch microseconds `time_us`, and an `attributes` object. Correlated rows carry `trace_id` and `span_id`; child rows also have `parent_span_id`. Use `attributes.request_id` to locate a gateway request. Private failure context is opt-in and may appear under `body`; select metadata instead of dumping whole records.

For an upstream authentication failure followed by `503` responses, look for `gateway.routing.cooldown` at `info` level. The `cooldown.phase` values `started` and `extended` report the auth failure time and effective deadline; `blocked` links a candidate skip to its request and reports the blocking class and scope. `released` reports the first observation of auth cooldown expiry (`expired`) or verified replacement before expiry (`credential_replaced`), not a successful inference or a background timer event. `cooldown.failure_at_us` and `cooldown.expires_at_us` are wall-clock estimates for correlation; routing uses monotonic time. Match successful `gateway.credential.caller_finished` events by Provider and configured account name when available. The events do not include credential material or upstream error bodies.

```sh
tail -n 100 events.jsonl | jq -c '{time_us, name, level, request_id: .attributes.request_id, error: .attributes["error.type"]}'
```

### Recent Generation cache usage

Set `diagnostics.generation_usage: true` at `info` or `debug`. New `gateway.operation.finished` rows for Chat, Responses, and Messages include these fields after the gateway accepts the conversation context:

| Attribute | Meaning |
|---|---|
| `agent_id` | Configured identifier of the authenticated client key. The credential itself is never included. |
| `session_tag` | Opaque, Agent-scoped tag for a declared session. Restarts break tag continuity. Requests with no declared session have no tag; neither inferred cache affinity nor a cache key is a session identifier. |
| `provider`, `account`, `upstream_model` | Known target metadata from the last attempt. The public model remains `morphiecore.model`. |
| `usage.observed` | Whether the last attempt yielded operation-level token counts after upstream EOF and decoder validation. This is independent of successful client handoff and never sums retry attempts. |
| `usage.input_tokens`, `usage.input_relation`, `usage.input_total_tokens` | Input as represented by the usage report, its cache-accounting basis, and the comparable total including cached input where known. A disjoint report needs all three counts: uncached input, cache reads and cache writes. |
| `usage.cached_input_tokens`, `usage.cache_write_input_tokens`, `usage.output_tokens`, `usage.reasoning_tokens`, `usage.total_tokens` | Available operation-level counts from source usage; a missing field is unknown, not zero. Totals and reasoning may overlap other counts. |

The rows are best-effort, not retroactive or a billing ledger. The query below shows the 20 most recently active declared sessions in the last 24 hours **within the last 50,000 log lines**. `cache_hit_pct` is the sum of cache-read tokens divided by the sum of comparable input tokens, over only the requests with both counts and positive input. `cache_samples` reports that coverage; no samples yields `null`.

```sh
tail -n 50000 events.jsonl | jq -Rn '
  (now - 86400) as $cutoff
  | [inputs | fromjson?
     | select(.time_us >= ($cutoff * 1000000) and .name == "gateway.operation.finished"
              and .attributes.session_tag != null)
     | {time_us, a: .attributes}]
  | group_by([.a.agent_id, .a.session_tag])
  | map(
      (map(.a | select(."usage.cached_input_tokens" != null
                       and ."usage.input_total_tokens" > 0))) as $samples
      | {agent_id: first.a.agent_id, session_tag: first.a.session_tag,
         last_seen_us: (map(.time_us) | max),
         requests: length, cache_samples: ($samples | length),
         input_tokens: ($samples | map(."usage.input_total_tokens") | add // 0),
         cached_tokens: ($samples | map(."usage.cached_input_tokens") | add // 0),
         output_tokens_observed: (map(.a."usage.output_tokens") | add)}
      | .cache_hit_pct = (if .input_tokens > 0 then 100 * .cached_tokens / .input_tokens else null end)
    )
  | sort_by(-.last_seen_us)[:20]'
```

### Inspect a request timeline

With `diagnostics.timeline` enabled, completed spans include monotonic `duration_us`. To inspect an individual request, select it first, then convert the selected milestones and spans to Chrome Trace JSON. The conversion excludes attributes and bodies; keep the result private. No tracing backend or browser is needed on the gateway host.

```sh
umask 077
jq -c --arg request "$request_id" '
  select(.attributes.request_id == $request and (.kind == "span" or .kind == "milestone"))
' events.jsonl |
jq -s '
  (map(.span_id) | unique | to_entries
   | map({key: (.value | tostring), value: (.key + 1)}) | from_entries) as $tracks
  | {traceEvents: map(
      {name, ts: .time_us, pid: 1, tid: $tracks[(.span_id | tostring)]}
      + if .kind == "span" then {ph: "X", dur: .duration_us}
        else {ph: "i", s: "t"} end
    )}
' > trace.json
```

Open `trace.json` in [Perfetto](https://perfetto.dev/docs/visualization/perfetto-ui), or analyze it with [Trace Processor](https://perfetto.dev/docs/analysis/trace-processor). A span's duration is elapsed time, including async waits, not CPU time.
