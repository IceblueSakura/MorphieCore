/** Native Pi provider: built-in transports and model storage, bounded gateway discovery. */
import {
	clampThinkingLevel, createAssistantMessageEventStream, createProvider, envApiKeyAuth, getCurrentTools,
	type AssistantMessage, type ModelsStoreEntry, type ProviderStreams, type RefreshModelsContext,
	type SimpleStreamOptions, type Tool, type TranscriptContext,
} from "@earendil-works/pi-ai";
// Pi's extension loader exposes supported lazy transports through its compat alias.
// This uses no legacy global dispatch or catalog registry.
import { anthropicMessagesApi, openAICompletionsApi, openAIResponsesApi } from "@earendil-works/pi-ai/compat";
import { modelCatalog, providerId, type DropReason, type GatewayModel } from "./catalog.ts";
import { apis, type GatewayApi, type Policy } from "./policy.ts";

const maximumBytes = 1024 * 1024;
const safeMessage = /^morphiecore: [\x20-\x7e]{1,200}$/;
// Pi consumes `models`. Only the original discovery document can be reprojected under a new policy.
type CatalogSnapshot = ModelsStoreEntry & { source: string; discovery: string };
export type DiscoveryEvent =
	| { type: "projected"; models: number; dropped: Partial<Record<DropReason, number>>; toolPreflightWarnings: number }
	| { type: "failed"; cause: string };

async function discovery(policy: Policy, context: RefreshModelsContext, signal: AbortSignal) {
	signal.throwIfAborted();
	const key = context.credential?.type === "api_key" ? context.credential.key : undefined;
	if (!key) throw new Error("morphiecore: configure /login morphiecore or MORPHIECORE_API_KEY");
	if (context.baseUrl !== undefined && context.baseUrl !== policy.baseUrl) {
		throw new Error("morphiecore: configure the gateway origin in the extension policy, not models.json");
	}
	let response: Response;
	try {
		response = await fetch(`${policy.baseUrl}/v1/morphiecore/models`, {
			headers: { authorization: `Bearer ${key}`, accept: "application/json" }, redirect: "error", signal,
		});
	} catch {
		signal.throwIfAborted();
		throw new Error("morphiecore: discovery connection failed; no redirect or alternate endpoint was followed");
	}
	try {
		if (!response.ok) throw new Error(`morphiecore: discovery HTTP ${response.status}`);
		if (response.headers.get("content-type")?.split(";", 1)[0].trim().toLowerCase() !== "application/json") {
			throw new Error("morphiecore: discovery must return application/json");
		}
		const length = response.headers.get("content-length");
		if (length !== null && (!/^\d+$/.test(length) || Number(length) > maximumBytes)) throw new Error("morphiecore: discovery exceeds byte limit");
		if (!response.body) throw new Error("morphiecore: missing discovery body");
		const reader = response.body.getReader();
		const chunks: Uint8Array[] = [];
		let total = 0;
		try {
			for (;;) {
				signal.throwIfAborted();
				const next = await reader.read().catch(() => {
					signal.throwIfAborted();
					throw new Error("morphiecore: could not read discovery body");
				});
				if (next.done) break;
				total += next.value.byteLength;
				if (total > maximumBytes) throw new Error("morphiecore: discovery exceeds byte limit");
				chunks.push(next.value);
			}
		} finally {
			await reader.cancel().catch(() => {});
			reader.releaseLock();
		}
		try { return new TextDecoder("utf-8", { fatal: true }).decode(Buffer.concat(chunks, total)); }
		catch { throw new Error("morphiecore: malformed discovery JSON"); }
	} finally {
		await response.body?.cancel().catch(() => {});
	}
}

function prefersStrict(tool: Tool): boolean {
	const intent = tool.constrainedSampling;
	return !!intent && intent.type === "json_schema" && intent.strict === "prefer";
}
function resolveStrictPreferences(context: TranscriptContext): TranscriptContext {
	// Partial discovery does not qualify optional strictness for the active inventory.
	let changed = false;
	const messages = context.messages.map(message => {
		if (message.role !== "system" || !message.toolsAdded?.some(prefersStrict)) return message;
		changed = true;
		return { ...message, toolsAdded: message.toolsAdded.map(tool =>
			prefersStrict(tool) ? { ...tool, constrainedSampling: false as const } : tool,
		) };
	});
	return changed ? { ...context, messages } : context;
}

function requestOptions(endpoint: string, current: GatewayModel, input?: SimpleStreamOptions): SimpleStreamOptions {
	const session = input?.cacheRetention === "none" ? undefined : input?.sessionId;
	if (session && (session.length > 256 || !/^[\x21-\x7e]+$/.test(session) || session.includes(","))) {
		throw new Error("morphiecore: invalid conversation identity");
	}
	const headers = { ...input?.headers };
	if (session && !Object.keys(headers).some(name => name.toLowerCase() === "x-morphiecore-conversation-id")) {
		headers["X-MorphieCore-Conversation-Id"] = session;
	}
	const fetch: typeof globalThis.fetch = (resource, init) => {
		const url = new URL(typeof resource === "string" || resource instanceof URL ? resource : resource.url);
		// Pi's Anthropic SDK uses the beta Messages resource even without beta headers.
		if (url.href !== endpoint && !(endpoint.endsWith("/messages") && url.href === `${endpoint}?beta=true`)) {
			throw new Error("morphiecore: request destination is not the configured gateway operation");
		}
		return (input?.fetch ?? globalThis.fetch)(resource, { ...init, redirect: "error" });
	};
	const options: SimpleStreamOptions = { ...input, headers, fetch, transport: "sse", maxRetries: input?.maxRetries ?? 0 };
	if (options.maxTokens !== undefined) options.maxTokens = Math.min(options.maxTokens, current.maxTokens);
	// Unlike OpenAI, Pi's adaptive Messages serializer doesn't clamp a stale effort itself.
	if (options.reasoning) {
		const level = clampThinkingLevel(current, options.reasoning);
		options.reasoning = level === "off" ? undefined : level;
	}
	return options;
}

function requestInput(model: GatewayModel, context: TranscriptContext): GatewayModel["input"] {
	let input = model.input;
	for (const message of context.messages) {
		const placement = message.role === "user" ? "user" : message.role === "toolResult" ? "tool_result" : undefined;
		if (!placement || !Array.isArray(message.content)) continue;
		for (const part of message.content) {
			if (part.type !== "image") continue;
			if (!model.imageInputs[placement].includes(part.mimeType)) {
				const source = placement === "user" ? "user attachments" : "tool results";
				throw new Error(`morphiecore: this route does not advertise this image format for ${source}; select a compatible model or omit the image from the request`);
			}
			// Pi uses the same switch for both roles. A qualified tool image
			// must survive serialization even when attachments are unavailable.
			if (!input.includes("image")) input = ["text", "image"];
		}
	}
	return input;
}

function gatewayStream(api: ProviderStreams, endpoint: string, findModel: (id: string) => GatewayModel | undefined): ProviderStreams {
	function guard(stream: ProviderStreams["streamSimple"]): ProviderStreams["streamSimple"] {
		return (model, context, input) => {
			try {
				input?.signal?.throwIfAborted();
				const current = findModel(model.id);
				if (!current || model.provider !== providerId || model.api !== current.api || model.baseUrl !== current.baseUrl) {
					throw new Error("morphiecore: selected model is no longer available at this gateway; reselect it with /model");
				}
				const compat = current.compat;
				const strict = compat && ("supportsStrictTools" in compat ? compat.supportsStrictTools
					: "supportsStrictMode" in compat && compat.supportsStrictMode);
				if (!strict && getCurrentTools(context.messages).some(tool => {
					const intent = tool.constrainedSampling;
					return intent && intent.type === "json_schema" && intent.strict === "require";
				})) {
					throw new Error("morphiecore: this route is not qualified for required JSON-schema tool constraints");
				}
				// The session can still hold the previous projection until the tool loop settles.
				const wireModel = { ...current, input: requestInput(current, context),
					// OpenAI needs explicit strict:false; Messages omits strict for ordinary tools.
					compat: current.api === apis.messages ? compat : { ...compat, supportsStrictMode: true } };
				return stream(wireModel, resolveStrictPreferences(context), requestOptions(endpoint, current, input));
			} catch (error) {
				const result = createAssistantMessageEventStream();
				const reason = input?.signal?.aborted ? "aborted" : "error";
				const message: AssistantMessage = {
					role: "assistant", api: model.api, provider: model.provider, model: model.id, content: [],
					stopReason: reason, timestamp: Date.now(),
					usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0,
						cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } },
					errorMessage: reason === "aborted" ? "Request was aborted" : error instanceof Error && safeMessage.test(error.message)
						? error.message : "morphiecore: could not prepare gateway request",
				};
				result.push({ type: "error", reason, error: message });
				result.end(message);
				return result;
			}
		};
	}
	return {
		stream: guard(api.stream),
		streamSimple: guard(api.streamSimple),
	};
}

export function createMorphieCoreProvider(policy: Policy, lifetime: AbortSignal, report: (event: DiscoveryEvent) => void) {
	let models: GatewayModel[] = [];
	const { promise: cacheReady, resolve: cacheRestored } = Promise.withResolvers<void>();
	const findModel = (id: string) => models.find(model => model.id === id);
	const apiRoot = `${policy.baseUrl}/v1`;
	const emit = (event: DiscoveryEvent) => {
		try { report(event); } catch { /* Diagnostics never change discovery. */ }
	};
	const provider = createProvider<GatewayApi>({
		id: providerId, name: "MorphieCore", baseUrl: policy.baseUrl,
		auth: { apiKey: envApiKeyAuth("MorphieCore Agent API key", ["MORPHIECORE_API_KEY"]) },
		models: [],
		api: {
			[apis.chat_completions]: gatewayStream(openAICompletionsApi(), `${apiRoot}/chat/completions`, findModel),
			[apis.responses]: gatewayStream(openAIResponsesApi(), `${apiRoot}/responses`, findModel),
			[apis.messages]: gatewayStream(anthropicMessagesApi(), `${apiRoot}/messages`, findModel),
		},
	});
	return {
		...provider,
		getModels: () => models,
		getAllModels: () => models,
		cacheReady,
		async refreshModels(context: RefreshModelsContext) {
			if (!context.allowNetwork) {
				const stored = context.stored;
				let restored: GatewayModel[] = [];
				if (stored?.source === policy.baseUrl && "discovery" in stored) {
					try {
						if (typeof stored.discovery !== "string" || Buffer.byteLength(stored.discovery) > maximumBytes) {
							throw new Error("invalid cached discovery body");
						}
						restored = modelCatalog(stored.discovery, policy).models;
					} catch {
						// Throwing from Pi's cache phase would also prevent network repair.
						emit({ type: "failed", cause: "invalid cached discovery document" });
						restored = models;
					}
				}
				await context.publish({ update: () => { models = restored; cacheRestored(); } });
				return;
			}
			// Native Pi restores cached state separately before every network phase.
			const timeout = AbortSignal.timeout(policy.timeoutSeconds * 1000);
			const signal = AbortSignal.any([context.signal, lifetime, timeout]);
			try {
				const document = await discovery(policy, context, signal);
				const next = modelCatalog(document, policy);
				signal.throwIfAborted();
				const persist: CatalogSnapshot = { models: next.models, checkedAt: Date.now(), source: policy.baseUrl, discovery: document };
				if (await context.publish({ persist, update: () => { models = next.models; } })) {
					emit({ type: "projected", models: models.length, dropped: next.dropped,
						toolPreflightWarnings: models.filter(model => model.agentToolPreflight).length });
				}
			} catch (error) {
				if (context.signal.aborted || lifetime.aborted) throw error;
				const cause = timeout.aborted ? `discovery timed out after ${policy.timeoutSeconds}s`
					: error instanceof Error && safeMessage.test(error.message)
						? error.message.slice("morphiecore: ".length) : "could not refresh the gateway catalog";
				emit({ type: "failed", cause });
				throw new Error(`morphiecore: ${cause}`);
			}
		},
	};
}
