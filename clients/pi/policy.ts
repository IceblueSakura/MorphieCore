/** Trusted endpoint and client planning choices; never credentials. */
import { readFileSync } from "node:fs";
import { isAbsolute } from "node:path";

export const apis = {
	chat_completions: "openai-completions", responses: "openai-responses", messages: "anthropic-messages",
} as const;
export type Protocol = keyof typeof apis;
export type GatewayApi = typeof apis[Protocol];
export function modelBaseUrl(origin: string, api: GatewayApi): string {
	return api === "anthropic-messages" ? origin : `${origin}/v1`;
}
export interface ModelOverride {
	protocol?: Protocol;
	contextWindow?: number;
	maxTokens?: number;
}
export interface Policy {
	baseUrl: string;
	protocols: Protocol[];
	contextWindow: number;
	maxTokens: number;
	timeoutSeconds: number;
	modelOverrides: Record<string, ModelOverride>;
}
export function record(value: unknown): Record<string, unknown> {
	if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("morphiecore: expected an object");
	return value as Record<string, unknown>;
}
export function positive(value: unknown): number {
	if (typeof value !== "number" || !Number.isSafeInteger(value) || value <= 0) {
		throw new Error("morphiecore: expected a positive safe integer");
	}
	return value;
}
function baseUrl(value: unknown): string {
	if (typeof value !== "string" || !/^https?:\/\/[^\s/?#@\\]+\/?$/i.test(value)) {
		throw new Error("morphiecore: set MORPHIECORE_BASE_URL or configure baseUrl as a gateway origin without /v1");
	}
	let url: URL;
	try { url = new URL(value); } catch { throw new Error("morphiecore: invalid baseUrl"); }
	if (url.username || url.password || url.search || url.hash
		|| !["http:", "https:"].includes(url.protocol)
		|| url.protocol === "http:" && !["localhost", "127.0.0.1", "[::1]"].includes(url.hostname)
		|| url.pathname !== "/") {
		throw new Error("morphiecore: baseUrl must be an HTTPS or loopback HTTP origin without path, credentials, query or fragment");
	}
	return url.origin;
}
function protocol(value: unknown): Protocol {
	if (typeof value !== "string" || !Object.hasOwn(apis, value)) throw new Error("morphiecore: invalid Generation protocol");
	return value as Protocol;
}
function readSettings(): unknown {
	const path = process.env.MORPHIECORE_PI_CONFIG?.trim();
	if (!path) return { baseUrl: process.env.MORPHIECORE_BASE_URL?.trim() };
	// A project directory must never decide where the user's Agent key is sent.
	if (!isAbsolute(path)) throw new Error("morphiecore: MORPHIECORE_PI_CONFIG must be an absolute file path");
	try { return JSON.parse(readFileSync(path, "utf8").replace(/^\uFEFF/, "")); }
	catch { throw new Error("morphiecore: cannot read MORPHIECORE_PI_CONFIG as UTF-8 JSON"); }
}

export function loadPolicy(): Policy {
	const defaults = {
		protocols: ["responses", "chat_completions", "messages"],
		contextWindow: 131072, maxTokens: 2048, timeoutSeconds: 5, modelOverrides: {},
	};
	const settings = record(readSettings());
	if (Object.keys(settings).some(key => key !== "baseUrl" && !Object.hasOwn(defaults, key))) {
		throw new Error("morphiecore: unknown policy field");
	}
	const input = { ...defaults, ...settings };
	if (!Array.isArray(input.protocols) || !input.protocols.length) {
		throw new Error("morphiecore: protocols must be a nonempty list");
	}
	const preferences = input.protocols.map(protocol);
	if (new Set(preferences).size !== preferences.length) throw new Error("morphiecore: duplicate protocol preference");
	const timeoutSeconds = positive(input.timeoutSeconds);
	if (timeoutSeconds > 30) throw new Error("morphiecore: discovery timeout exceeds 30 seconds");
	const modelOverrides: Record<string, ModelOverride> = Object.create(null);
	const overrides = record(input.modelOverrides);
	if (Object.keys(overrides).length > 64) throw new Error("morphiecore: too many model overrides");
	for (const [id, raw] of Object.entries(overrides)) {
		if (!id || id.length > 256 || /[\s\x00-\x1f\x7f]/.test(id)) throw new Error("morphiecore: invalid override model ID");
		const fields = record(raw);
		if (Object.keys(fields).some(key => !["protocol", "contextWindow", "maxTokens"].includes(key))) throw new Error("morphiecore: unknown model override field");
		modelOverrides[id] = {
			...(fields.protocol === undefined ? {} : { protocol: protocol(fields.protocol) }),
			...(fields.contextWindow === undefined ? {} : { contextWindow: positive(fields.contextWindow) }),
			...(fields.maxTokens === undefined ? {} : { maxTokens: positive(fields.maxTokens) }),
		};
	}
	return { baseUrl: baseUrl(settings.baseUrl), protocols: preferences, contextWindow: positive(input.contextWindow),
		maxTokens: positive(input.maxTokens), timeoutSeconds, modelOverrides };
}
