# MorphieCore client plugins

Choose the adapter for the application that sends your requests. Both use the gateway's [Generation Text discovery contract](../docs/usage/api-reference.md#generation-text-model-discovery) and the host's own model picker, credential manager and streaming transports. Neither requires a Rust toolchain, a local gateway process or a client-side model list.

| Application | Install | Connect |
|---|---|---|
| [Pi](pi/README.md) | `pi install ./clients/pi` from the repository root, or install the extracted package directory | Set `MORPHIECORE_BASE_URL` and use `/login morphiecore` or `MORPHIECORE_API_KEY` |
| [OpenCode Desktop](opencode/README.md) | Copy `morphiecore.js` to the server's global `plugins` directory | Choose **Connect provider → MorphieCore** and enter the origin and Agent key |

Use the final HTTPS origin without `/v1`. Only loopback addresses may use HTTP. Give each user their own Agent key through a separate secure channel. Share the plugin files, not your profile or credentials. A cached catalog allows offline selection, not offline inference.

For contributor checks, see [installed-client acceptance](../docs/development.md#installed-client-acceptance).
