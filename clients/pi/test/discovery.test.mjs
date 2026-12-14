import assert from "node:assert/strict";
import { test } from "node:test";
import { mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

assert(process.env.PI_PACKAGE_DIR, "Set PI_PACKAGE_DIR to the installed @earendil-works/pi-coding-agent directory");
const packageDir = await realpath(process.env.PI_PACKAGE_DIR);
const { getSupportedThinkingLevels, clampThinkingLevel } = await import(pathToFileURL(join(packageDir, "../pi-ai/dist/models.js")));
const { normalizeContext } = await import(pathToFileURL(join(packageDir, "../pi-ai/dist/utils/transcript.js")));
const { loadExtensions } = await import(pathToFileURL(join(packageDir, "dist/core/extensions/loader.js")));
const entry = resolve(import.meta.dirname, "../index.ts");
const origin = "http://127.0.0.1:1";
const policy = { baseUrl: origin, protocols: ["responses"], contextWindow: 131072, maxTokens: 1024, timeoutSeconds: 2,
	modelOverrides: { capped: { contextWindow: 262144, maxTokens: 16384 } } };
function descriptor(id, context, input, output) {
	return { id, name: id, owned_by: "Test Lab", interfaces: [{ task: "generation", protocol: "responses", delivery_modes: ["json", "sse"], generation: {
		scope: "route_common", composition: "not_asserted", input: { text: { state: "faithful" }, image: [] }, output: { text: { state: "faithful" } },
		features: { function_tools: { state: "faithful" }, max_output_tokens: { state: "faithful" },
			strict_tool_schema: { state: "faithful" } },
		token_limits: { purpose: "planning", context_window_tokens: context, max_input_tokens: input, max_output_tokens: output },
		reasoning: { activation: { state: "unavailable" }, effort: { reasoning: {
			state: "faithful", values: ["low", "high", "max"], compatibility_values: ["minimal", "medium", "xhigh"],
		} } },
	} }] };
}
const document = { object: "morphiecore.model_list", scope: "generation_text", coverage: "partial",
	unlisted: "not_assessed", provider_effectiveness: "not_asserted", full_loop: "not_asserted", data: [
	descriptor("native", 1048576, 786432, 65536),
	descriptor("input-only", null, 1048576, 65536),
	descriptor("unknown", null, null, null),
	descriptor("capped", 1048576, 786432, 65536),
] };

async function fixture(t, defaults = policy) {
	const root = await mkdtemp(join(tmpdir(), "pi-discovery-"));
	const previous = process.env.MORPHIECORE_PI_CONFIG;
	const previousFetch = globalThis.fetch;
	t.after(async () => {
		globalThis.fetch = previousFetch;
		if (previous === undefined) delete process.env.MORPHIECORE_PI_CONFIG; else process.env.MORPHIECORE_PI_CONFIG = previous;
		await rm(root, { recursive: true, force: true });
	});
	const path = join(root, "policy.json");
	process.env.MORPHIECORE_PI_CONFIG = path;
	async function load(settings = defaults) {
		await writeFile(path, JSON.stringify(settings));
		const loaded = await loadExtensions([entry], root);
		assert.deepEqual(loaded.errors, []);
		return { loaded, provider: loaded.runtime.pendingNativeProviderRegistrations[0].provider };
	}
	const publish = async publication => {
		if (publication.persist !== undefined) refresh.stored = JSON.parse(JSON.stringify(publication.persist));
		publication.update?.();
		return true;
	};
	const refresh = { credential: { type: "api_key", key: "synthetic-discovery-key" }, allowNetwork: true,
		force: true, signal: new AbortController().signal, publish };
	return { load, refresh };
}

test("a standalone install needs only a gateway origin; an explicit policy owns the destination", async t => {
	const { load, refresh } = await fixture(t);
	const path = process.env.MORPHIECORE_PI_CONFIG;
	const previous = process.env.MORPHIECORE_BASE_URL;
	t.after(() => {
		if (previous === undefined) delete process.env.MORPHIECORE_BASE_URL; else process.env.MORPHIECORE_BASE_URL = previous;
	});
	delete process.env.MORPHIECORE_PI_CONFIG;
	process.env.MORPHIECORE_BASE_URL = origin;
	const { provider } = await load();
	globalThis.fetch = async url => {
		assert.equal(url, `${origin}/v1/morphiecore/models`);
		return Response.json(document);
	};
	await provider.refreshModels(refresh);
	const unknown = provider.getModels().find(model => model.id === "unknown");
	assert.deepEqual([unknown.contextWindow, unknown.maxTokens], [131072, 2048]);
	process.env.MORPHIECORE_PI_CONFIG = path;
	const configured = await load({ baseUrl: "https://gateway.example" });
	assert.equal(configured.provider.baseUrl, "https://gateway.example");
	process.env.MORPHIECORE_PI_CONFIG = "project.json";
	const result = await loadExtensions([entry], import.meta.dirname);
	assert.equal(result.runtime.pendingNativeProviderRegistrations.length, 0);
	assert.match(result.errors[0].error, /absolute file path/);
});

test("offline discovery reapplies current policy to gateway facts, scoped to the same origin", async t => {
	const { load, refresh } = await fixture(t);
	globalThis.fetch = async () => Response.json(document);
	await (await load()).provider.refreshModels(refresh);
	const settings = { ...policy, contextWindow: 64000, maxTokens: 512, modelOverrides: {} };
	const offline = { ...refresh, allowNetwork: false };
	const { provider } = await load(settings);
	await provider.refreshModels(offline);
	const limits = id => {
		const { contextWindow, maxTokens } = provider.getModels().find(m => m.id === id);
		return [contextWindow, maxTokens];
	};
	assert.deepEqual(limits("unknown"), [64000, 512]);
	assert.deepEqual(limits("capped"), [1048576, 65536], "a removed cap must not become a gateway limit");
	const other = await load({ ...settings, baseUrl: "https://other.example" });
	await other.provider.refreshModels(offline);
	assert.deepEqual(other.provider.getModels(), []);
	const damaged = (await load(settings)).provider;
	await damaged.refreshModels({ ...offline, stored: { ...offline.stored, discovery: "{" } });
	assert.deepEqual(damaged.getModels(), [], "projected models alone cannot authorize a request");
	await damaged.refreshModels(refresh);
	assert.deepEqual(damaged.getModels(), provider.getModels(), "network repair and offline projection agree");
});

test("a running tool loop uses the latest gateway limits, effort and output controls before Pi goes idle", async t => {
	const { load, refresh } = await fixture(t, { ...policy, protocols: ["responses", "messages"] });
	const { provider } = await load();
	const response = descriptor("new-a", 100000, null, 65536);
	const message = descriptor("new-b", 100000, null, 65536);
	message.interfaces[0].protocol = "messages";
	const reasoning = message.interfaces[0].generation.reasoning;
	reasoning.activation = { state: "faithful", values: ["adaptive"] };
	reasoning.effort.response = { state: "faithful", values: ["low", "high"] };
	globalThis.fetch = async () => Response.json({ ...document, data: [response, message] });
	await provider.refreshModels(refresh);
	const [activeResponse, activeMessage] = provider.getModels();
	const generation = response.interfaces[0].generation;
	generation.token_limits.max_output_tokens = 2048;
	generation.reasoning.effort.reasoning.values = ["high"];
	reasoning.effort.response.values = ["high"];
	await provider.refreshModels(refresh);
	async function send(model, options = {}) {
		let body;
		const result = await provider.streamSimple(model, { messages: [{ role: "user", content: "go", timestamp: 0 }] }, {
			apiKey: "synthetic", env: {}, reasoning: "low", ...options,
			fetch: async (_url, init) => {
				body = JSON.parse(init.body);
				return Response.json({ error: { message: "captured" } }, { status: 400 });
			},
		}).result();
		assert(body, result.errorMessage);
		return body;
	}
	const wire = await send(activeResponse);
	assert.equal(wire.max_output_tokens, 2048);
	assert.equal(wire.reasoning.effort, "high");
	assert.equal((await send(activeMessage)).output_config.effort, "high");
	assert.equal((await send(activeResponse, { maxTokens: 8192 })).max_output_tokens, 2048);
	assert.equal((await send(activeResponse, { maxTokens: 512 })).max_output_tokens, 512);
	generation.features.max_output_tokens = { state: "unavailable" };
	await provider.refreshModels(refresh);
	assert(!Object.hasOwn(await send(activeResponse), "max_output_tokens"));
	assert.equal(activeResponse.maxTokens, 65536, "do not mutate Pi's active selection mid-loop");
});

test("gateway discovery supplies native Pi choices, real context and input-only planning through refresh, storage and requests", { timeout: 10000 }, async t => {
	const { load, refresh } = await fixture(t);
	const { loaded, provider } = await load();
	let requests = 0;
	globalThis.fetch = async (url, init) => {
		requests++;
		assert.equal(url, `${origin}/v1/morphiecore/models`);
		assert.equal(init.redirect, "error");
		assert.equal(new Headers(init.headers).get("authorization"), "Bearer synthetic-discovery-key");
		return Response.json(document);
	};
	await provider.refreshModels(refresh);
	const native = provider.getModels().find(model => model.id === "native");
	assert.equal(native.contextWindow, 1048576, "a known input ceiling must not replace the real total context");
	assert.equal(native.maxTokens, 65536, "global fallback must not cap an advertised output maximum");
	assert.deepEqual(getSupportedThinkingLevels(native), ["low", "high", "max"]);
	const inputOnly = provider.getModels().find(model => model.id === "input-only");
	assert.equal(inputOnly.contextWindow, 1048576, "input-only capacity is a planning fallback, never input plus output");
	const unknown = provider.getModels().find(model => model.id === "unknown");
	assert.equal(unknown.contextWindow, 131072);
	assert.equal(unknown.maxTokens, 1024);
	const capped = provider.getModels().find(model => model.id === "capped");
	assert.equal(capped.contextWindow, 262144);
	assert.equal(capped.maxTokens, 16384);
	const restarted = (await load()).provider;
	await restarted.refreshModels({ ...refresh, allowNetwork: false });
	const restored = restarted.getModels().find(model => model.id === "native");
	assert.deepEqual(getSupportedThinkingLevels(restored), ["low", "high", "max"]);
	assert.equal(restored.contextWindow, native.contextWindow);
	assert.equal(requests, 1, "offline restoration must not discover");
	globalThis.fetch = async () => { requests++; return Response.json({ error: "unavailable" }, { status: 503 }); };
	await assert.rejects(restarted.refreshModels(refresh), /discovery HTTP 503/);
	assert.deepEqual(restarted.getModels(), provider.getModels(), "failed refresh retains the qualified catalog");
	assert.equal(requests, 2);
	const expanded = structuredClone(document);
	for (const row of expanded.data) {
		row.preferred_interface = { state: "assessed", protocol: "chat_completions", uniform: true };
		row.interfaces[0].delivery_modes.push("future_mode");
		row.interfaces[0].generation.reasoning.effort.reasoning.values.push("future_effort");
		row.interfaces.unshift(...["messages", "interactions", "future_protocol", "chat_completions"].map(protocol =>
			({ task: "generation", protocol, delivery_modes: ["future_mode"] })));
	}
	globalThis.fetch = async () => Response.json(expanded);
	await restarted.refreshModels(refresh);
	assert.deepEqual(restarted.getModels(), provider.getModels(), "extra protocols and modes must not change a Responses-only projection");
	const interfaces = expanded.data[0].interfaces;
	interfaces.unshift({ task: "generation", protocol: "responses", delivery_modes: ["json"] });
	await assert.rejects(restarted.refreshModels(refresh), /duplicate Generation interface/);
	expanded.data[0].interfaces = [];
	await assert.rejects(restarted.refreshModels(refresh), /invalid interface list/);
	assert.deepEqual(restarted.getModels(), provider.getModels(), "ambiguous or malformed directories retain the previous projection");
	globalThis.fetch = async () => Response.json({ ...document, padding: "x".repeat(300000) });
	await restarted.refreshModels(refresh);
	assert.deepEqual(restarted.getModels(), provider.getModels(), "a growing complete directory remains discoverable");
	globalThis.fetch = async () => new Response(new Uint8Array((1 << 20) + 1), {
		headers: { "content-type": "application/json" },
	});
	await assert.rejects(restarted.refreshModels(refresh), /discovery exceeds byte limit/);
	assert.deepEqual(restarted.getModels(), provider.getModels(), "an oversized directory retains the last valid catalog");
	let request;
	await restarted.streamSimple(restored, { messages: [{ role: "user", content: "go", timestamp: 0 }] }, {
		apiKey: "synthetic", env: {}, reasoning: "max", sessionId: "synthetic-session", timeoutMs: 2000,
		fetch: async (url, init) => {
			assert.equal(init.redirect, "error");
			request = { url, headers: new Headers(init.headers), body: JSON.parse(init.body) };
			return Response.json({ error: { message: "synthetic capture complete" } }, { status: 400 });
		},
	}).result();
	assert(request, "the native transport must reach the request boundary");
	assert.equal(new URL(request.url).origin, origin);
	assert.equal(request.headers.get("x-morphiecore-conversation-id"), "synthetic-session");
	assert.equal(request.headers.get("x-morphiecore-responses-profile"), null);
	assert.equal(request.body.reasoning.effort, "max");
	assert.equal(request.body.max_output_tokens, 65536);
	assert.equal(request.body.store, false);
	const noCache = await restarted.streamSimple(restored, { messages: [{ role: "user", content: "go", timestamp: 0 }] }, {
		apiKey: "synthetic", env: {}, cacheRetention: "none", sessionId: "synthetic-session",
		fetch: async (_url, init) => {
			request = { headers: new Headers(init.headers), body: JSON.parse(init.body) };
			return Response.json({ error: { message: "synthetic capture complete" } }, { status: 400 });
		},
	}).result();
	assert.equal(noCache.stopReason, "error", "the synthetic HTTP error is preserved");
	assert.equal(request.headers.has("x-morphiecore-conversation-id"), false);
	assert.equal(request.headers.has("session-id"), false);
	assert.equal(Object.hasOwn(request.body, "prompt_cache_key"), false);
	// The active/scoped model may still be an older object after registry refresh.
	let active = { ...restored, contextWindow: 131072, maxTokens: 1024, thinkingLevelMap: undefined };
	let thinking = "medium", idle = false, changes = 0;
	loaded.runtime.getThinkingLevel = () => thinking;
	loaded.runtime.setModel = async model => { active = model; changes++; return true; };
	loaded.runtime.setThinkingLevel = level => { thinking = clampThinkingLevel(active, level); };
	const context = { get model() { return active; }, isIdle: () => idle,
		modelRegistry: { find: (providerId, id) => restarted.getModels().find(model => model.provider === providerId && model.id === id) } };
	const settled = loaded.extensions[0].handlers.get("agent_settled")[0];
	await settled({ type: "agent_settled", aborted: false }, context);
	assert.equal(changes, 0, "never replace metadata during an active request");
	idle = true;
	await settled({ type: "agent_settled", aborted: false }, context);
	assert.equal(changes, 1);
	assert.equal(active.contextWindow, 1048576);
	assert.equal(thinking, "high", "keep preference under native Pi clamping");
	active = { ...active, contextWindow: 131072 };
	await loaded.extensions[0].handlers.get("model_select")[0]({ type: "model_select", model: active }, context);
	assert.equal(changes, 2, "scoped cycling also reconciles stale metadata");
	assert.equal(active.contextWindow, 1048576);

	const user = { messages: [{ role: "user", content: "go", timestamp: 0 }] };
	const neverFetch = async () => { assert.fail("an invalid selection must not reach fetch"); };
	const foreign = await restarted.streamSimple({ ...restored, baseUrl: "https://other.example/v1" }, user, {
		apiKey: "synthetic", fetch: neverFetch,
	}).result();
	assert.match(foreign.errorMessage, /reselect it with \/model/);
	globalThis.fetch = async () => Response.json({ ...document, data: [] });
	await restarted.refreshModels(refresh);
	const removed = await restarted.streamSimple(restored, user, { apiKey: "synthetic", fetch: neverFetch }).result();
	assert.match(removed.errorMessage, /reselect it with \/model/);
});

test("native protocol selection and offline replay keep attachment and tool image domains separate", { timeout: 10000 }, async t => {
	const { load, refresh } = await fixture(t, { ...policy, protocols: ["responses", "chat_completions", "messages"],
		modelOverrides: { pinned: { protocol: "responses" } } });
	const attachment = { placement: "user", source: "inline", detail: "auto", state: "faithful", mime_types: ["image/png"] };
	const tool = { ...attachment, placement: "tool_result" };
	const modelWithImages = (id, image) => {
		const row = descriptor(id, 1050000, 922000, 128000);
		row.interfaces[0].generation.input.image = image;
		return row;
	};
	const userOnly = modelWithImages("attachments", [attachment, { ...attachment, detail: "omitted", mime_types: ["image/jpeg"] }]);
	const toolOnly = modelWithImages("tools", [tool]);
	const both = modelWithImages("vision", [attachment, tool]);
	const chat = modelWithImages("native-chat", [attachment, tool]);
	chat.preferred_interface = { state: "assessed", protocol: "chat_completions", uniform: true };
	const iface = structuredClone(chat.interfaces[0]);
	iface.protocol = "chat_completions";
	iface.generation.input.image = [{ ...attachment, detail: "omitted" }, { ...attachment, mime_types: ["image/jpeg"] }];
	chat.interfaces.push(iface);
	const jsonOnly = structuredClone(chat);
	jsonOnly.id = "json-only";
	jsonOnly.interfaces[1].delivery_modes = ["json"];
	const messages = structuredClone(both);
	messages.id = "new-server-model";
	messages.preferred_interface = { state: "assessed", protocol: "messages", uniform: true };
	const native = structuredClone(messages.interfaces[0]);
	native.protocol = "messages";
	native.generation.input.image = [attachment, tool].map(domain => ({ ...domain, detail: "omitted" }));
	native.generation.reasoning.activation = { state: "faithful", values: ["adaptive", "disabled"] };
	native.generation.reasoning.effort.response = { state: "faithful", values: ["medium", "high", "future_effort"] };
	messages.interfaces.push(native);
	globalThis.fetch = async () => Response.json({ ...document, data: [userOnly, toolOnly, both, chat, jsonOnly, messages,
		{ ...chat, id: "pinned" }, { ...chat, id: "unassessed", preferred_interface: { state: "not_assessed", protocol: null } },
		{ ...chat, id: "unsupported", preferred_interface: { state: "assessed", protocol: "interactions" } },
	] });
	await (await load()).provider.refreshModels(refresh);
	const { provider: cached } = await load();
	await cached.refreshModels({ ...refresh, allowNetwork: false });
	const byId = id => cached.getModels().find(model => model.id === id);
	const userModel = byId("attachments");
	const toolModel = byId("tools");
	const vision = byId("vision");
	const nativeChat = byId("native-chat");
	const nativeMessages = byId(messages.id);
	assert.equal(nativeMessages.api, "anthropic-messages");
	assert.match(nativeMessages.label, /Test Lab.*messages.*tool images/);
	assert.doesNotMatch(nativeChat.label, /tool images/);
	assert.equal(nativeMessages.baseUrl, origin);
	assert.deepEqual(getSupportedThinkingLevels(nativeMessages), ["off", "medium", "high"]);
	assert.equal(nativeChat.api, "openai-completions");
	assert.deepEqual(nativeChat.input, ["text", "image"]);
	for (const id of ["json-only", "pinned", "unassessed", "unsupported"]) assert.equal(byId(id).api, "openai-responses", id);
	assert.deepEqual(userModel.input, ["text", "image"]);
	assert.deepEqual(toolModel.input, ["text"]);
	assert.deepEqual(vision.input, ["text", "image"]);
	assert.equal(userModel.contextWindow, 1050000, "partial image support does not change capacity");

	const png = data => ({ type: "image", mimeType: "image/png", data });
	const user = { role: "user", content: [png("AQID")], timestamp: 0 };
	const call = { role: "assistant", api: vision.api, provider: vision.provider, model: vision.id,
		content: [{ type: "toolCall", id: "call_inspect", name: "inspect", arguments: {} }], stopReason: "toolUse", timestamp: 1,
		usage: { input: 1, output: 1, cacheRead: 0, cacheWrite: 0, totalTokens: 2,
			cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } } };
	const toolResult = { role: "toolResult", toolName: "inspect", toolCallId: "call_inspect", isError: false,
		content: [{ type: "text", text: "result" }, png("BAUG")], timestamp: 2 };
	async function capture(model, messages) {
		const context = normalizeContext({ messages });
		const before = structuredClone(context);
		let wire;
		const outcome = await cached.streamSimple(model, context, { apiKey: "synthetic", env: {},
			fetch: async (_url, init) => {
				wire = JSON.parse(init.body);
				return Response.json({ error: { message: "synthetic capture complete" } }, { status: 400 });
			},
		}).result();
		assert.deepEqual(context, before);
		return { input: wire?.input ?? wire?.messages, error: outcome.errorMessage };
	}
	const asImage = data => ({ type: "input_image", image_url: `data:image/png;base64,${data}`, detail: "auto" });
	const userWire = await capture({ ...userModel, input: ["text"] }, [user]);
	assert.deepEqual(userWire.input.find(item => item.role === "user").content, [asImage("AQID")]);
	const jpeg = { ...user, content: [{ ...png("AQID"), mimeType: "image/jpeg" }] };
	const messagesWire = await capture(nativeMessages, [user, { ...call, api: nativeMessages.api, model: messages.id }, toolResult]);
	assert(messagesWire.input, messagesWire.error);
	const [attachmentWire, , resultWire] = messagesWire.input;
	assert.equal(attachmentWire.content[0].source.data, "AQID");
	assert.equal(resultWire.content[0].type, "tool_result");
	assert.equal(resultWire.content[0].content.find(part => part.type === "image").source.data, "BAUG");
	assert.match((await capture(nativeMessages, [jpeg])).error, /image format for user attachments/);
	const chatWire = await capture(nativeChat, [user]);
	assert.deepEqual(chatWire.input.find(item => item.role === "user").content,
		[{ type: "image_url", image_url: { url: "data:image/png;base64,AQID" } }]);
	assert.match((await capture(nativeChat, [jpeg])).error, /image format for user attachments/);
	const chatTool = await capture(nativeChat, [user, { ...call, api: nativeChat.api, model: nativeChat.id }, toolResult]);
	assert.equal(chatTool.input, undefined, "never move a tool image into a Chat user message");
	assert.match(chatTool.error, /image format for tool results/);
	const rejectedUser = await capture(userModel, [jpeg]);
	assert.equal(rejectedUser.input, undefined);
	assert.match(rejectedUser.error, /image format for user attachments/);
	const rejectedTool = await capture(userModel, [user, call, toolResult]);
	assert.equal(rejectedTool.input, undefined);
	assert.match(rejectedTool.error, /image format for tool results/);
	const toolWire = await capture(toolModel, [{ ...user, content: "Inspect" }, call, toolResult]);
	const visionWire = await capture(vision, [user, call, toolResult]);
	assert(visionWire.input, visionWire.error);
	assert(toolWire.input, toolWire.error);
	assert.deepEqual(visionWire.input.find(item => item.role === "user").content, [asImage("AQID")]);
	for (const { input } of [toolWire, visionWire]) {
		const result = input.find(item => item.type === "function_call_output");
		assert.equal(result.call_id, "call_inspect");
		assert.deepEqual(result.output, [{ type: "input_text", text: "result" }, asImage("BAUG")]);
	}
	globalThis.fetch = async () => Response.json({ ...document, data: [modelWithImages("vision", [attachment])] });
	await cached.refreshModels(refresh);
	const staleTool = await capture(vision, [user, call, toolResult]);
	assert.equal(staleTool.input, undefined);
	assert.match(staleTool.error, /image format for tool results/);
});

test("partial strict discovery never promotes preferences or relaxes requirements in native provider requests", { timeout: 10000 }, async t => {
	const { load, refresh } = await fixture(t, { ...policy, protocols: ["responses", "chat_completions", "messages"] });
	const chat = descriptor("chat", 65536, null, 8192);
	chat.interfaces[0].protocol = "chat_completions";
	const messages = descriptor("messages", 65536, null, 8192);
	messages.interfaces[0].protocol = "messages";
	const relaxed = descriptor("relaxed", 65536, null, 8192);
	relaxed.interfaces[0].generation.features.strict_tool_schema = {
		state: "approved_adaptation", rules: ["bailian.relax-function-strictness.v1"],
	};
	relaxed.interfaces[0].generation.agent_defaults = {
		profiles: { tools: { sse: { state: "unavailable" } } },
	};
	globalThis.fetch = async () => Response.json({ ...document, data: [
		descriptor("responses", 65536, null, 8192), chat, messages, relaxed,
	] });
	await (await load()).provider.refreshModels(refresh);
	const { provider: cached } = await load();
	globalThis.fetch = async () => { throw new Error("offline restoration must not discover"); };
	await cached.refreshModels({ ...refresh, allowNetwork: false });

	const preferred = { name: "probe", description: "Synthetic distinct strings",
		parameters: { type: "object", properties: { xs: { type: "array", items: { type: "string" }, uniqueItems: true } },
			required: ["xs"], additionalProperties: false },
		constrainedSampling: { type: "json_schema", strict: "prefer" } };
	const open = { name: "open", description: "Synthetic open schema",
		parameters: { type: "object", properties: { x: { type: "string" } } } };
	const required = { name: "required", description: "Synthetic strict requirement",
		parameters: { type: "object", properties: { x: { type: "integer" } }, required: ["x"], additionalProperties: false },
		constrainedSampling: { type: "json_schema", strict: "require" } };
	const grammar = { name: "grammar", description: "Synthetic grammar preference",
		parameters: { type: "object", properties: { input: { type: "string" } }, required: ["input"] },
		constrainedSampling: { type: "grammar", variants: { openai_regex: "OK" } } };
	async function capture(method, model, context) {
		const before = structuredClone(context);
		let body, calls = 0;
		const result = await cached[method](model, context, { apiKey: "synthetic", env: {},
			fetch: async (_url, init) => {
				calls++;
				body = JSON.parse(init.body);
				return Response.json({ error: { message: "synthetic capture complete" } }, { status: 400 });
			},
		}).result();
		assert.deepEqual(context, before, "projection must not mutate source history or schemas");
		return { tools: body?.tools?.map(tool => tool.function ?? tool), result, calls };
	}
	const nativeMessages = cached.getModels().find(model => model.id === "messages");
	const native = await capture("streamSimple", nativeMessages, normalizeContext({
		messages: [{ role: "user", content: "go", timestamp: 0 }], tools: [preferred, required],
	}));
	assert.equal(native.calls, 1);
	assert.deepEqual(native.tools.map(tool => tool.strict), [undefined, true]);
	assert.deepEqual(native.tools[0].input_schema, preferred.parameters);
	for (const model of cached.getModels().filter(model => model.id === "responses" || model.id === "chat")) {
		assert.equal(model.compat.supportsStrictMode, true, "explicit require retains native support after cache restoration");
		for (const method of ["stream", "streamSimple"]) {
			const ordinary = await capture(method, model, normalizeContext({
				messages: [{ role: "user", content: "go", timestamp: 0 }], tools: [preferred, open, grammar],
			}));
			assert.equal(ordinary.calls, 1);
			assert.deepEqual(ordinary.tools.map(tool => tool.name), ["probe", "open", "grammar"]);
			assert(ordinary.tools.every(tool => tool.strict === false));
			assert.deepEqual(ordinary.tools[0].parameters, preferred.parameters);
			assert.deepEqual(ordinary.tools[1].parameters, open.parameters);
			assert.deepEqual(ordinary.tools[2].parameters, grammar.parameters);

			const demanded = await capture(method, model, normalizeContext({
				messages: [{ role: "user", content: "go", timestamp: 0 }], tools: [preferred, required],
			}));
			assert.equal(demanded.calls, 1);
			assert.deepEqual(demanded.tools.map(tool => tool.strict), [false, true]);
			assert.deepEqual(demanded.tools[1].parameters, required.parameters);

			const invalid = await capture(method, model, normalizeContext({
				messages: [{ role: "user", content: "go", timestamp: 0 }],
				tools: [{ ...required, parameters: { type: "object", patternProperties: { "^x": { type: "string" } } } }],
			}));
			assert.equal(invalid.calls, 0, "unsupported require must not fall back to a non-strict request");
			assert.equal(invalid.result.stopReason, "error");
			assert.match(invalid.result.errorMessage, /requires JSON-schema constrained sampling/);

			const replacement = { ...preferred, parameters: { type: "object", properties: { replacement: { type: "boolean" } } } };
			const changed = await capture(method, model, normalizeContext({ tools: [preferred, open], messages: [
				{ role: "system", content: "", timestamp: 0, toolsRemoved: [{ name: "open" }],
					toolsAdded: [{ ...preferred, name: "late" }] },
				{ role: "system", content: "", timestamp: 0, toolsAdded: [replacement] },
				{ role: "user", content: "go", timestamp: 0 },
			] }));
			assert.equal(changed.calls, 1);
			assert.deepEqual(changed.tools.map(tool => tool.name).sort(), ["late", "probe"]);
			assert(changed.tools.every(tool => tool.strict === false));
			assert.deepEqual(changed.tools.find(tool => tool.name === "probe").parameters, replacement.parameters);
		}
	}
	const relaxedModel = cached.getModels().find(model => model.id === "relaxed");
	assert.equal(relaxedModel.compat.supportsStrictMode, false);
	assert.equal(relaxedModel.agentToolPreflight, "unavailable", "a negative sample is advisory, not a catalog filter");
	const user = { role: "user", content: "go", timestamp: 0 };
	const soft = await capture("streamSimple", relaxedModel, normalizeContext({ messages: [user], tools: [preferred] }));
	assert.equal(soft.calls, 1);
	assert.equal(soft.tools[0].strict, false, "Responses omission is not equivalent to disabling strictness");
	const hard = normalizeContext({ messages: [user], tools: [required] });
	const rejected = await capture("streamSimple", relaxedModel, hard);
	assert.equal(rejected.calls, 0, "required strictness must not reach a route that can relax it");
	assert.match(rejected.result.errorMessage, /not qualified for required JSON-schema/);
});
