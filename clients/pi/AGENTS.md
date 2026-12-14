# Pi adapter maintenance

Inherit the [repository rules](../../AGENTS.md). Keep [installation and policy](README.md) independent of any workstation. No host paths, model-name branches, credential files or required companion extensions. Pi supplies the SDK and resolves API keys. Never report raw gateway bodies or headers.

- `index.ts` owns provider lifetime, optional diagnostic events and idle model reconciliation. Let Pi initiate interactive/RPC and model-picker discovery. Await cache restoration before extension-initiated refreshes. Do not refresh just because a user starts, resumes or forks a session. Unregister only the owned provider on replacement.
- `policy.ts` owns defaults and validates the trusted origin and overrides. `catalog.ts` projects gateway facts for the selected streaming interface. Treat the Agent sample preflights as advisory. Use native effort values and keep image placement, detail and MIME domains separate.
- `provider.ts` owns bounded discovery, same-origin native cache publication and the request boundary. Never infer limits or capabilities from cached Pi projections. Use current capabilities even mid-loop. Preserve cancellation, destination checks, explicit no-cache intent and stateless native transports. OpenAI ordinary tools require explicit `strict: false`; Messages omits the flag. Never weaken required strictness or mutate the caller's tools.
- Keep the `package.json` manifest aligned with the distributable files. Run [adapter and gateway checks](../../docs/development.md#installed-client-acceptance) against the current unwrapped Pi package.
