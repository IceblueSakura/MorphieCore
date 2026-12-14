/** Project the gateway's Generation Text contract into native Pi chat-model metadata. */
import type { Model, ModelThinkingLevel, ThinkingLevelMap } from "@earendil-works/pi-ai";
import { apis, modelBaseUrl, positive, record, type GatewayApi, type Policy, type Protocol } from "./policy.ts";

export const providerId = "morphiecore";
const thinkingLevels = ["off", "minimal", "low", "medium", "high", "xhigh", "max"] as const satisfies readonly ModelThinkingLevel[];
type ImagePlacement = "user" | "tool_result";
type ImageInputs = Record<ImagePlacement, readonly string[]>;
type PreflightWarning = "unavailable" | "non_uniform";
export type GatewayModel = Model<GatewayApi> & {
	imageInputs: ImageInputs;
	agentToolPreflight?: PreflightWarning;
	agentReasoningPreflight?: PreflightWarning;
};
function label(value: unknown, maximum = 256): string {
	if (typeof value !== "string" || !value || value.length > maximum || /[\x00-\x1f\x7f]/.test(value)) {
		throw new Error("morphiecore: invalid discovery label");
	}
	return value;
}
function capability(value: unknown): boolean {
	if (value === undefined) return false;
	const item = record(value);
	if (typeof item.state !== "string") throw new Error("morphiecore: invalid capability state");
	if (item.state === "approved_adaptation") {
		if (!Array.isArray(item.rules) || !item.rules.length
			|| new Set(item.rules).size !== item.rules.length) throw new Error("morphiecore: invalid adaptation rules");
		item.rules.forEach(rule => label(rule, 128));
	}
	return item.state === "faithful" || item.state === "approved_adaptation";
}
function choices(value: unknown, allowed: readonly string[]): string[] {
	if (!capability(value)) return [];
	const values = record(value).values;
	if (!Array.isArray(values) || !values.length || new Set(values).size !== values.length
		|| values.some(v => typeof v !== "string" || !v)) {
		throw new Error("morphiecore: invalid control choices");
	}
	return values.filter(v => allowed.includes(v));
}
function limit(value: unknown): number | undefined {
	return value === null ? undefined : positive(value);
}
function preflightWarning(profile: unknown): PreflightWarning | undefined {
	if (profile === undefined) return;
	const sse = record(profile).sse;
	const state = sse === undefined ? undefined : record(sse).state;
	return state === "unavailable" || state === "non_uniform" ? state : undefined;
}
/** Advertised limits win; policy values fill omissions; only a per-model override caps an advertised value. */
function planningBudgets(id: string, policy: Policy, context?: number, output?: number) {
	const override = policy.modelOverrides[id];
	const contextWindow = Math.min(context ?? override?.contextWindow ?? policy.contextWindow, override?.contextWindow ?? Infinity);
	const maxTokens = Math.min(output ?? override?.maxTokens ?? policy.maxTokens, override?.maxTokens ?? Infinity, contextWindow);
	return { contextWindow, maxTokens };
}
/** Why a listed model produced no Pi chat model, counted per discovery for debug logs. */
export type DropReason = "no_protocol" | "text" | "function_tools" | "output_control" | "output_budget";
function inlineImageInputs(value: unknown, protocol: Protocol): ImageInputs {
	if (!Array.isArray(value)) throw new Error("morphiecore: invalid image domains");
	const formats = { user: new Set<string>(), tool_result: new Set<string>() };
	for (const raw of value) {
		const domain = record(raw);
		const placement = domain.placement;
		// Pi Chat omits detail and moves tool images into user messages. Never authorize that rewrite.
		if ((placement !== "user" && placement !== "tool_result")
			|| domain.source !== "inline" || domain.detail !== (protocol === "responses" ? "auto" : "omitted")
			|| (protocol === "chat_completions" && placement === "tool_result") || !capability(domain)) continue;
		if (!Array.isArray(domain.mime_types) || !domain.mime_types.length
			|| new Set(domain.mime_types).size !== domain.mime_types.length) {
			throw new Error("morphiecore: invalid image MIME domain");
		}
		for (const mime of domain.mime_types) formats[placement].add(label(mime, 128));
	}
	return { user: [...formats.user], tool_result: [...formats.tool_result] };
}
export function modelCatalog(document: string, policy: Policy) {
	let value: unknown;
	try { value = JSON.parse(document); }
	catch { throw new Error("morphiecore: malformed discovery JSON"); }
	const envelope = record(value);
	if (envelope.object !== "morphiecore.model_list" || envelope.scope !== "generation_text"
		|| envelope.coverage !== "partial" || envelope.unlisted !== "not_assessed"
		|| envelope.provider_effectiveness !== "not_asserted" || envelope.full_loop !== "not_asserted"
		|| !Array.isArray(envelope.data)) throw new Error("morphiecore: invalid Text discovery envelope");
	const seen = new Set<string>();
	const models: GatewayModel[] = [];
	const dropped: Partial<Record<DropReason, number>> = {};
	for (const raw of envelope.data) {
		const item = record(raw);
		const id = label(item.id);
		if (/\s/.test(id) || seen.has(id)) throw new Error("morphiecore: invalid or duplicate public model ID");
		seen.add(id);
		const override = policy.modelOverrides[id];
		const allowed = override?.protocol ? [override.protocol] : policy.protocols;
		const hint = item.preferred_interface === undefined ? undefined : record(item.preferred_interface);
		const native = hint?.state === "assessed" ? allowed.find(protocol => protocol === hint.protocol) : undefined;
		const preferences = native ? [native, ...allowed.filter(protocol => protocol !== native)] : allowed;
		// The response byte budget bounds the directory. Only index protocols this client can use.
		if (!Array.isArray(item.interfaces) || !item.interfaces.length) throw new Error("morphiecore: invalid interface list");
		const interfaces = new Map<Protocol, Record<string, unknown>>();
		for (const rawInterface of item.interfaces) {
			const iface = record(rawInterface);
			if (iface.task !== "generation") continue;
			const protocol = allowed.find(protocol => protocol === iface.protocol);
			if (!protocol) continue;
			if (interfaces.has(protocol)) throw new Error("morphiecore: duplicate Generation interface");
			interfaces.set(protocol, iface);
		}
		const before = models.length;
		let reason: DropReason = "no_protocol";
		for (const protocol of preferences) {
			const iface = interfaces.get(protocol);
			if (!iface) continue;
			if (!Array.isArray(iface.delivery_modes) || !iface.delivery_modes.length
				|| new Set(iface.delivery_modes).size !== iface.delivery_modes.length
				|| iface.delivery_modes.some(mode => typeof mode !== "string" || !mode)) throw new Error("morphiecore: invalid delivery modes");
			if (!iface.delivery_modes.includes("sse")) continue;
			const generation = record(iface.generation);
			if (generation.scope !== "route_common" || generation.composition !== "not_asserted") throw new Error("morphiecore: invalid Generation scope");
			const input = record(generation.input);
			const outputContent = record(generation.output);
			if (!capability(input.text) || !capability(outputContent.text)) { reason = "text"; continue; }
			const imageInputs = inlineImageInputs(input.image, protocol);
			const features = record(generation.features);
			// Pi has no metadata switch that reliably disables its active tools.
			// Do not turn unknown or rejected tool support into a working Agent claim.
			if (!capability(features.function_tools)) { reason = "function_tools"; continue; }
			const outputControl = capability(features.max_output_tokens);
			if (protocol !== "responses" && !outputControl) { reason = "output_control"; continue; }
			const limits = record(generation.token_limits);
			if (limits.purpose !== "planning") throw new Error("morphiecore: invalid token-limit purpose");
			const context = limit(limits.context_window_tokens);
			const inputCapacity = limit(limits.max_input_tokens);
			const output = limit(limits.max_output_tokens);
			// Prefer the actual total window; an input-only maximum is a planning fallback.
			const { contextWindow, maxTokens } = planningBudgets(id, policy, context ?? inputCapacity, output);
			// Pi raises explicit Responses caps below 16 to 16.
			if (protocol === "responses" && outputControl && maxTokens < 16) { reason = "output_budget"; continue; }
			const reasoning = record(generation.reasoning);
			const modes = choices(reasoning.activation, ["enabled", "disabled", "adaptive"]);
			const effort = record(reasoning.effort);
			// Only native choices belong in Pi's picker; compatibility_values remain gateway input aliases.
			const messages = protocol === "messages";
			const levels = messages && !modes.includes("adaptive") ? []
				: choices(messages ? effort.response : effort.reasoning, thinkingLevels.filter(level => level !== "off"));
			const thinkingLevelMap = Object.fromEntries(thinkingLevels.map(level => [level,
				level === "off" ? (modes.includes("disabled") ? "none" : null) : levels.includes(level) ? level : null,
			])) as ThinkingLevelMap;
			// Admitting a strict declaration with a named loss does not preserve its constraint.
			const strictSchema = features.strict_tool_schema;
			const strict = capability(strictSchema) && record(strictSchema).state === "faithful";
			const profiles = generation.agent_defaults === undefined ? {} : record(record(generation.agent_defaults).profiles);
			const model: Omit<GatewayModel, "api" | "compat"> = {
				type: "chat", id, name: label(item.name), provider: providerId,
				label: `${label(item.owned_by, 128)} · ${protocol}${imageInputs.tool_result.length ? " · tool images" : ""}`,
				baseUrl: modelBaseUrl(policy.baseUrl, apis[protocol]),
				agentToolPreflight: preflightWarning(profiles.tools),
				agentReasoningPreflight: preflightWarning(profiles.reasoning),
				imageInputs,
				input: imageInputs.user.length ? ["text", "image"] : ["text"],
				reasoning: levels.length > 0, thinkingLevelMap,
				// Discovery carries no prices. Zero means unpriced here, not free inference.
				cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow, maxTokens,
			};
			if (messages) models.push({ ...model, api: apis.messages, compat: {
				forceAdaptiveThinking: modes.includes("adaptive"), supportsStrictTools: strict,
				supportsMessageThreads: false, supportsTemperature: false, supportsLongCacheRetention: false,
				supportsMidConvoSystemMessages: true,
			} });
			else if (protocol === "chat_completions") models.push({ ...model, api: apis.chat_completions, compat: {
				supportsStore: false, supportsDeveloperRole: false, supportsReasoningEffort: levels.length > 0,
				supportsUsageInStreaming: true, supportsFinishReason: true, maxTokensField: "max_completion_tokens",
				thinkingFormat: "openai", supportsStrictMode: strict, supportsLongCacheRetention: false,
				sendSessionAffinityHeaders: false, supportsMidConvoSystemMessages: false,
			} });
			else models.push({ ...model, api: apis.responses, compat: {
				supportsDeveloperRole: false, supportsStrictMode: strict, supportsMaxOutputTokens: outputControl,
				supportsLongCacheRetention: false, supportsMidConvoSystemMessages: false,
				supportsAdditionalTools: false, supportsToolSearch: false,
			} });
			break; // One configured public interface per model; never retry through another API.
		}
		if (models.length === before) dropped[reason] = (dropped[reason] ?? 0) + 1;
	}
	return { models: models.sort((a, b) => a.id.localeCompare(b.id)), dropped };
}
