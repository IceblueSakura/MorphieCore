// OpenCode 2 server plugin. Copy this file alone into the global plugins directory.
const id = "morphiecore"
const maxBytes = 1 << 20
const routes = {
  responses: { package: "@opencode/ai/providers/openai-compatible-responses", path: "/responses" },
  chat_completions: { package: "@opencode/ai/providers/openai-compatible", path: "/chat/completions" },
  messages: { package: "@opencode/ai/providers/anthropic-compatible", path: "/messages" },
}

function originOf(value) {
  if (typeof value !== "string" || !/^https?:\/\/[^\s/?#@\\]+\/?$/i.test(value)) return
  const url = URL.parse(value)
  if (!url || url.username || url.password || url.pathname !== "/") return
  if (url.protocol === "https:" || ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname)) return url.origin
}

function positive(capability) {
  return capability?.state === "faithful" || (capability?.state === "approved_adaptation" &&
    Array.isArray(capability.rules) && capability.rules.length > 0)
}

function choices(capability) {
  return positive(capability) && Array.isArray(capability.values) ? capability.values : []
}

function variants(protocol, reasoning) {
  const messages = protocol === "messages"
  const modes = choices(reasoning.activation)
  const levels = messages && !modes.includes("adaptive") ? []
    : choices(messages ? reasoning.effort.response : reasoning.effort.reasoning)
  // Compatibility aliases are accepted inputs, not additional native settings.
  const efforts = levels.filter(level => ["minimal", "low", "medium", "high", "xhigh", "max"].includes(level))
  if (modes.includes("disabled")) efforts.unshift("none")
  return efforts.map(effort => ({
    id: effort,
    body: messages
      ? effort === "none" ? { thinking: { type: "disabled" } }
        : { thinking: { type: "adaptive" }, output_config: { effort } }
      : protocol === "responses" ? { reasoning: { effort } } : { reasoning_effort: effort },
  }))
}

function limit(value) {
  if (value === null || (Number.isSafeInteger(value) && value > 0)) return value
  throw new Error("Invalid MorphieCore planning limit")
}

function label(value) {
  if (typeof value !== "string" || !value || value.length > 256 || /[\x00-\x1f\x7f]/.test(value)) {
    throw new Error("Invalid MorphieCore label")
  }
  return value
}

function catalog(text) {
  if (typeof text !== "string" || Buffer.byteLength(text) > maxBytes) throw new Error("Invalid catalog size")
  const doc = JSON.parse(text)
  if (doc.object !== "morphiecore.model_list" || doc.scope !== "generation_text" || !Array.isArray(doc.data)) {
    throw new Error("Invalid MorphieCore discovery document")
  }
  const seen = new Set()
  const models = []
  for (const row of doc.data) {
    const modelID = label(row.id)
    if (seen.has(modelID) || /\s/.test(modelID) || !Array.isArray(row.interfaces) || !row.interfaces.length) {
      throw new Error("Invalid MorphieCore model descriptor")
    }
    seen.add(modelID)
    // OpenCode reserves '#' for variants. An unaddressable model must not hide the rest.
    if (modelID.includes("#")) continue
    const preferred = row.preferred_interface?.state === "assessed" ? row.preferred_interface.protocol : undefined
    const order = new Set([preferred, ...Object.keys(routes)])
    for (const protocol of order) {
      if (typeof protocol !== "string" || !Object.hasOwn(routes, protocol)) continue
      const matches = row.interfaces.filter(item => item.task === "generation" && item.protocol === protocol)
      if (matches.length > 1) throw new Error("Ambiguous MorphieCore interface")
      const iface = matches[0]
      if (!iface) continue
      if (!Array.isArray(iface.delivery_modes)) throw new Error("Invalid delivery modes")
      if (!iface.delivery_modes.includes("sse")) continue
      const g = iface.generation
      if (g.scope !== "route_common" || g.token_limits.purpose !== "planning") throw new Error("Invalid capability scope")
      if (!positive(g.input.text) || !positive(g.output.text) || !positive(g.features.function_tools)) continue
      const outputControl = positive(g.features.max_output_tokens)
      if (!outputControl && protocol !== "responses") continue
      const limits = g.token_limits
      const input = limit(limits.max_input_tokens)
      const context = limit(limits.context_window_tokens) ?? input ?? 131072
      const output = Math.min(limit(limits.max_output_tokens) ?? 2048, context)
      // OpenCode's stock adapters omit detail for inline user images, including Responses.
      const images = g.input.image.some(domain => domain.placement === "user" && domain.source === "inline" &&
        domain.detail === "omitted" && positive(domain) && Array.isArray(domain.mime_types) && domain.mime_types.length)
      const model = {
        id: modelID, modelID, providerID: id, type: "chat", name: `${label(row.name)} · ${label(row.owned_by)}`,
        package: routes[protocol].package,
        capabilities: { tools: true, input: images ? ["text", "image"] : ["text"], output: ["text"] },
        limit: { context, output, ...(input === null ? {} : { input }) },
        variants: variants(protocol, g.reasoning),
        compatibility: { supportsEffortUpdates: false, supportsThinkingBlockBinding: false,
          ...(protocol === "chat_completions" ? { maxTokensField: "max_completion_tokens" } : {}) },
        ...(protocol === "responses" ? { body: { store: false } } : {}),
        time: { released: 0 }, cost: [], status: "active", enabled: true,
      }
      models.push({ model, protocol, outputControl })
      break
    }
  }
  return models
}

async function discover(origin, key, signal) {
  const response = await fetch(`${origin}/v1/morphiecore/models`, {
    headers: { authorization: `Bearer ${key}`, accept: "application/json" },
    redirect: "error", signal: AbortSignal.any([signal, AbortSignal.timeout(5000)]),
  })
  try {
    if (!response.ok) return { status: response.status }
    if (!/^application\/json(?:;|$)/i.test(response.headers.get("content-type") ?? "") || !response.body ||
        Number(response.headers.get("content-length")) > maxBytes) throw new Error("Invalid discovery response")
    const chunks = []
    let size = 0
    for await (const chunk of response.body) {
      size += chunk.byteLength
      if (size > maxBytes) throw new Error("Catalog too large")
      chunks.push(chunk)
    }
    return { text: new TextDecoder("utf-8", { fatal: true }).decode(Buffer.concat(chunks, size)) }
  } finally {
    await response.body?.cancel().catch(() => {})
  }
}

export default {
  id,
  async setup(ctx) {
    await ctx.integration.transform(editor => {
      editor.update(id, integration => { integration.name = "MorphieCore" })
      editor.method.update({ integrationID: id, method: {
        type: "key", label: "MorphieCore Agent key",
        form: [{ type: "string", key: "origin", title: "MorphieCore gateway origin (without /v1)",
          placeholder: "https://gateway.example", required: true, format: "uri" }],
      } })
    })

    let active
    await ctx.provider.transform(editor => {
      editor.add({
        info: { id, name: "MorphieCore", integrationID: id, activation: "auto", package: routes.responses.package,
          settings: { baseURL: active?.baseURL, transport: "http", encoding: "none", compaction: { type: "summary" } } },
        models: active?.entries.map(entry => entry.model) ?? [], sourceConnection: active?.connection,
      })
    })

    const entryFor = model => active?.entries.find(entry => entry.model.id === model.id)
    for (const hook of ["context", "compaction"]) {
      await ctx.session.hook(hook, event => {
        if (entryFor(event.model)?.outputControl === false) delete event.options.maxTokens
      }, { providerID: id })
    }
    await ctx.session.hook("http.request", event => {
      const entry = entryFor(event.model)
      if (!entry || event.request.method !== "POST" || event.request.url !== active.baseURL + routes[entry.protocol].path) {
        event.response = Response.json({ error: { message: "MorphieCore model or destination changed. Reselect the model." } }, { status: 400 })
      }
    }, { providerID: id })

    const lifetime = new AbortController()
    let pending
    async function refresh() {
      if (lifetime.signal.aborted) return
      pending?.abort()
      pending = new AbortController()
      const signal = pending.signal
      const connection = await ctx.integration.connection.active(id)
      const credential = connection?.type === "credential" && await ctx.integration.connection.resolve(connection)
      const origin = credential?.type === "key" && originOf(credential.metadata?.origin)
      if (signal.aborted) return
      if (!origin) {
        await publish(undefined)
        if (connection) await ctx.integration.connection.status({ integrationID: id, connection,
          status: { status: "needs_auth", message: "Reconnect with an HTTPS origin without /v1, or loopback HTTP." } })
        return
      }
      const baseURL = `${origin}/v1`
      const cacheKey = `catalog/${connection.id}`
      if (active?.connection.id !== connection.id || active.baseURL !== baseURL) {
        let cached
        try {
          const saved = await ctx.storage.get(cacheKey)
          if (saved?.origin === origin) {
            cached = { connection, baseURL, entries: catalog(saved.text), text: saved.text }
          }
        } catch { /* A bad cache must not prevent network repair. */ }
        if (signal.aborted) return
        await publish(cached)
      }
      const { status, text } = await discover(origin, credential.key, signal)
      if (signal.aborted) return
      if (status === 401 || status === 403) {
        await publish(undefined)
        await ctx.storage.remove(cacheKey)
        await ctx.integration.connection.status({ integrationID: id, connection,
          status: { status: "needs_auth", message: "MorphieCore refused the Agent key. Reconnect to continue." } })
        return
      }
      if (status) return console.warn(`MorphieCore: discovery HTTP ${status}.`)
      if (connection.status) await ctx.integration.connection.status({ integrationID: id, connection, status: undefined })
      if (signal.aborted || active?.text === text) return
      const entries = catalog(text)
      await publish({ connection, baseURL, entries, text })
      if (!signal.aborted) await ctx.storage.set(cacheKey, { origin, text })
    }

    async function publish(next) {
      if (active === next) return
      active = next
      await ctx.provider.reload()
    }

    const update = () => refresh().catch(() => {
      if (!lifetime.signal.aborted) console.warn("MorphieCore: refresh failed. Check the gateway address and connection.")
    })
    const { signal } = lifetime
    const watch = async () => {
      for await (const event of ctx.event.subscribe({ types: ["credential.switched", "credential.updated"], signal })) {
        if (event.data.integrationID === id) void update()
      }
    }
    void watch().catch(() => { if (!signal.aborted) console.warn("MorphieCore: connection watcher stopped.") })
    await update()
    const timer = setInterval(update, 10 * 60 * 1000)
    return () => {
      clearInterval(timer)
      lifetime.abort()
      pending?.abort()
    }
  },
}
