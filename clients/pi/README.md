# MorphieCore for Pi

This local Pi package adds a `morphiecore` provider. It uses Pi's built-in OpenAI Responses, Chat Completions and Anthropic Messages adapters. No extra JavaScript packages or `models.json` entries are required.

## Install and connect

1. Install Pi with its current Node.js runtime. Extract the package into a **permanent** directory. From its parent directory run `pi install ./morphiecore-pi`. From a MorphieCore checkout use `pi install ./clients/pi` instead. Pi records the local path; do not delete or move it while installed.
2. Set `MORPHIECORE_BASE_URL` in the shell that starts Pi. Replace the example with your trusted gateway origin (no `/v1`, credentials, query or fragment). HTTPS is required except for loopback HTTP.

   ```sh
   export MORPHIECORE_BASE_URL=https://gateway.example
   pi
   ```

   In PowerShell:

   ```powershell
   $env:MORPHIECORE_BASE_URL = 'https://gateway.example'
   pi
   ```

3. In Pi, use `/login morphiecore` to save your **gateway Agent key**, or supply `MORPHIECORE_API_KEY` through your secret manager before starting Pi. Do not use a Provider token. The gateway receives the prompts, attachments and tool results you send. Do not point the provider at a different gateway while reusing a saved key.
4. Open `/model` and select `morphiecore/<public-model-id>`. The first discovery requires a connected session. `pi update --models` alone does not bootstrap an extension provider. If necessary reopen the picker after login. For a new terminal, set the origin again or use a persistent shell setting.

Use `pi list` to see installed sources, `pi remove ./morphiecore-pi` to remove the local package from its parent directory. Removing the extension does not revoke a gateway key. For updates, replace the package in place and restart Pi.

## Optional policy file

For overrides set `MORPHIECORE_PI_CONFIG` to an **absolute path** to a trusted UTF-8 JSON file outside projects. The file replaces the environment origin, requires its own `baseUrl`, and never contains a key. A missing or invalid configured file fails closed. The following values other than `baseUrl` are the defaults:

```json
{
  "baseUrl": "https://gateway.example",
  "protocols": ["responses", "chat_completions", "messages"],
  "contextWindow": 131072,
  "maxTokens": 2048,
  "timeoutSeconds": 5,
  "modelOverrides": {}
}
```

An entry in `modelOverrides` is keyed by a public model ID. Its optional `protocol` pins one interface. Optional `contextWindow` and `maxTokens` fill unknown limits or cap known values. Global limits only fill omissions. An input-only maximum supplies planning capacity when total context is unknown; it is never added to output. Pi's compaction settings remain independent.

## Discovery and requests

- `GET /v1/morphiecore/models` supplies IDs, names, developers, streaming interfaces and capabilities. The picker label includes the developer, selected client protocol and `tool images` when applicable. The plugin uses an eligible native recommendation, then policy order. It never retries through another API. Standalone tasks are excluded. Pi's zero cost display means unpriced, not free.
- Interactive and RPC startup and picker refresh use Pi's native discovery. Reload and print/JSON sessions refresh in the background. The 1 MiB discovery document is stored in Pi's model store and reinterpreted under the current policy. Offline startup or a failed refresh can reuse the same origin's cached document. The plugin does not follow discovery or generation redirects.
- Each request uses the latest published limits and capabilities, including inside a tool loop. Pi updates the selected model while idle. The thinking picker uses native effort values only, not compatibility aliases. Preflight warnings refer to sample requests, not general tool-loop qualification.
- Attachment and tool-result image formats are independent. Chat tool images are rejected rather than moved into a user message. `strict: prefer` uses ordinary tools; `strict: require` needs faithful schema support and still undergoes native validation. Responses uses `store: false`; Messages threads are disabled.
