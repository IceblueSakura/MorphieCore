import { isDeepStrictEqual } from "node:util";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { providerId } from "./catalog.ts";
import { loadPolicy } from "./policy.ts";
import { createMorphieCoreProvider } from "./provider.ts";

export default function (pi: ExtensionAPI) {
	const policy = loadPolicy();
	const lifetime = new AbortController();
	let session: ExtensionContext | undefined;
	const provider = createMorphieCoreProvider(policy, lifetime.signal, event => {
		if (lifetime.signal.aborted) return;
		try {
			pi.events.emit("logging:record", event.type === "failed" ? {
				extension: "morphiecore", level: "warn", event: "discovery.failed", fields: () => ({ cause: event.cause }),
			} : {
				extension: "morphiecore", level: "debug", event: "discovery.projected",
				fields: () => ({ models: event.models, toolPreflightWarnings: event.toolPreflightWarnings,
					...Object.fromEntries(Object.entries(event.dropped).map(([reason, count]) => [`dropped_${reason}`, count])) }),
			});
		} catch { /* Logging must not suppress user feedback or model reconciliation. */ }
		if (event.type === "failed" && session?.hasUI) {
			session.ui.notify(`MorphieCore discovery failed (${event.cause}); previous catalog retained.`, "warning");
		}
		if (event.type === "projected" && session) void synchronizeModel(session);
	});
	pi.registerProvider(provider);

	let synchronizing = false;
	let lastWarning: string | undefined;
	function checkPreflight(ctx: ExtensionContext) {
		if (!ctx.hasUI || lifetime.signal.aborted || !ctx.isIdle()) return;
		const current = ctx.model;
		const model = current?.provider === providerId ? provider.getModels().find(model => model.id === current.id) : undefined;
		const sample = model?.agentToolPreflight ? "tool"
			: model?.agentReasoningPreflight && pi.getThinkingLevel() !== "off" ? "reasoning" : undefined;
		const warning = model && sample && `MorphieCore: not all routes for ${model.id} accepted the gateway's sample ${sample} request.`;
		if (warning && warning !== lastWarning) ctx.ui.notify(warning, "warning");
		lastWarning = warning;
	}

	async function synchronizeModel(ctx: ExtensionContext) {
		if (synchronizing || lifetime.signal.aborted || !ctx.isIdle()) return;
		synchronizing = true;
		try {
			const current = ctx.model;
			const latest = current?.provider === providerId ? ctx.modelRegistry.find(providerId, current.id) : undefined;
			if (latest && !isDeepStrictEqual(current, latest)) {
				const thinking = pi.getThinkingLevel();
				if (await pi.setModel(latest) && !lifetime.signal.aborted) pi.setThinkingLevel(thinking);
			}
			checkPreflight(ctx);
		} catch {
			// A session or its authentication can change while an idle update is pending.
		} finally {
			synchronizing = false;
		}
	}

	async function start(ctx: ExtensionContext, discover: boolean) {
		// Registration schedules a cache-only refresh. Starting a network refresh before
		// that phase reaches the provider can let the cache-only refresh supersede it.
		await provider.cacheReady;
		if (lifetime.signal.aborted) return;
		try {
			if (discover && process.env.PI_OFFLINE === undefined) {
				await ctx.modelRegistry.refresh({ providers: [providerId], allowNetwork: true, force: true, signal: lifetime.signal });
			}
			await synchronizeModel(ctx);
		} catch {
			// Discovery failures are reported by the provider, including on native refresh paths.
		}
	}

	pi.on("session_start", (event, ctx) => {
		session = ctx;
		// Pi already owns TUI and RPC startup discovery. Only headless one-shots
		// and explicit reloads need an extension-initiated background refresh.
		void start(ctx, event.reason === "reload" || (event.reason === "startup" && (ctx.mode === "print" || ctx.mode === "json")));
	});
	// Registry refresh does not replace an already selected or scoped-cycle model.
	// Reconcile only at idle boundaries, keeping the user's preference under Pi's own clamping.
	pi.on("agent_settled", (_event, ctx) => synchronizeModel(ctx));
	pi.on("model_select", (_event, ctx) => synchronizeModel(ctx));
	pi.on("thinking_level_select", (_event, ctx) => {
		if (!synchronizing) checkPreflight(ctx);
	});
	pi.on("session_shutdown", (event, ctx) => {
		lifetime.abort();
		session = undefined;
		if (event.reason !== "quit" && ctx.modelRegistry.getRegisteredNativeProvider(providerId) === provider) {
			pi.unregisterProvider(providerId);
		}
	});
}
