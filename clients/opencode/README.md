# MorphieCore for OpenCode Desktop

This is a single-file **OpenCode 2 server plugin**, not a GUI theme or an OpenCode 1 plugin. It runs on the OpenCode server that handles your conversations. It uses OpenCode's own connection dialog, model picker and streaming adapters. No npm install, Node.js installation or model configuration is needed.

## Windows quick start

1. Use OpenCode Desktop 2 with the local Windows server (reference version: **2.5.1**). Obtain a trusted HTTPS gateway origin and your own **MorphieCore Agent key** from the operator. Do not use a Provider key, subscription token or OpenCode server password.
2. Extract the archive. In File Explorer open `%USERPROFILE%\.config\opencode\plugins` and create any missing folders. Copy just `morphiecore.js` there. Check that the filename does not end in `.txt`. With a custom config directory, use its `plugins` subdirectory instead. For WSL or a remote server, install on that server, not in the Windows renderer.
3. Fully quit and reopen OpenCode Desktop. If the background server was already running and the plugin is not listed, restart that server after saving your work.
4. Open **Connect provider**, search for **MorphieCore**, and enter the gateway origin, e.g. `https://gateway.example` or `https://gateway.example:8443`. Do not append `/v1`, a path, query or fragment. HTTP is accepted only for loopback. Enter the Agent key in the separate key field. OpenCode manages this credential; do not put it in the plugin or project configuration.
5. Open the model selector and choose a model under **MorphieCore**. Use the variant selector to choose a published thinking effort if available. Try a short text prompt before sharing files or using tools.

Only use a trusted server, gateway and plugins. The gateway receives the prompts, tools and attachments for the models you select. Discovery rejects redirects. Generation uses OpenCode's own HTTP stack; configure the final gateway origin directly, without redirects. Do not share an OpenCode profile, credential store or cache with the plugin.

## Behavior and troubleshooting

- The plugin reads `GET /v1/morphiecore/models` on startup, on connection changes and every ten minutes while loaded. It never fetches a public model list from a Provider. It uses the gateway's preferred usable interface, then Responses, Chat Completions or Messages. The plugin does not retry a request through another protocol.
- Only streaming Generation Text interfaces with basic function tools are listed. Variant choices use native `values`, not compatibility aliases. `none` means explicit thinking off. The model name includes the developer, not the account serving the request. Unknown prices are not a promise of free usage.
- Context uses the published total, then input capacity, then 131072 tokens. Unknown output capacity falls back to 2048. OpenCode can further reduce the output budget. An attachment icon means the interface declares at least one inline user image format with omitted detail. It does not guarantee every format or tool-result image is accepted.
- A failed discovery can leave cached models visible. The cache in OpenCode plugin storage is scoped to the saved connection and origin; it does not enable offline generation. A 401 or 403 clears that inventory and requests reconnection. If the model list stays empty, check the origin, TLS certificate, Agent key and whether the gateway exposes eligible models. A successful key save alone does not verify the gateway.
- To update, replace the single file. To remove, disconnect MorphieCore first if you also want to remove its saved login, then remove the plugin file and restart OpenCode. Removing the file alone is not credential revocation.
