/**
 * EVY approval gate for Pi (prototype: staged by the live approval probe only, never by a
 * production profile).
 *
 * Pi runs `tool_call` handlers after `tool_execution_start` and before the tool executes, and a
 * handler that returns `{ block: true }` or throws stops the call. This extension asks EVY about
 * every native tool call there, reads included, and only then lets Pi run it:
 *
 *   allow -> the tool runs
 *   ask   -> `ctx.ui.confirm` shows the exact target and proposed content; pi-acp forwards it as
 *            `session/request_permission` with the options `yes` / `no`
 *   other -> blocked; an unreachable, failing or malformed answer blocks too
 *
 * Fail closed by construction: the managed profile keeps `defaultTools: []`, so native tools exist
 * only because this extension activates them on `session_start`, after its hook is registered. A
 * missing or broken extension therefore leaves Pi with EVY's MCP tools alone.
 *
 * Every value (endpoint, credential, tool names, texts) comes from the JSON file named by
 * `EVY_APPROVAL_CONFIG`, written by the host for this launch.
 */
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

type Config = {
	runtime: string;
	decision_url: string;
	authorization: string;
	timeout_ms: number;
	/** Built-in tools this gate activates and checks. */
	native_tools: string[];
	/** Input fields that name a call's target, in order of preference. */
	target_fields: string[];
	outcomes: { allow: string; ask: string };
	messages: { denied: string; unavailable: string; declined: string };
};

function loadConfig(): Config {
	const path = process.env.EVY_APPROVAL_CONFIG;
	if (!path) throw new Error("EVY_APPROVAL_CONFIG is not set");
	return JSON.parse(readFileSync(path, "utf8")) as Config;
}

/** The exact operation: what the owner would be shown and what EVY decides on. */
function describe(config: Config, tool: string, input: Record<string, unknown>, cwd: string) {
	const field = config.target_fields.find((name) => typeof input[name] === "string");
	const raw = field ? String(input[field]) : "";
	// A path is resolved against the session directory; a command is shown as written.
	const target = field === "path" ? resolve(cwd, raw) : raw;
	const rest = Object.fromEntries(Object.entries(input).filter(([name]) => name !== field));
	const detail = typeof rest.content === "string" ? rest.content : JSON.stringify(rest, null, 2);
	return { title: `${tool} ${target}`, target, detail };
}

async function decide(config: Config, body: unknown, signal: AbortSignal | undefined): Promise<string> {
	const timeout = AbortSignal.timeout(config.timeout_ms);
	const response = await fetch(config.decision_url, {
		method: "POST",
		headers: { "content-type": "application/json", authorization: config.authorization },
		body: JSON.stringify(body),
		signal: signal ? AbortSignal.any([signal, timeout]) : timeout,
	});
	if (!response.ok) throw new Error(`decision endpoint answered ${response.status}`);
	const answer = (await response.json()) as { decision?: unknown };
	if (typeof answer.decision !== "string") throw new Error("decision endpoint sent no decision");
	return answer.decision;
}

export default function (pi: ExtensionAPI) {
	// Throws when the host staged no usable config: the extension then fails to load and never
	// activates a native tool.
	const config = loadConfig();
	const native = new Set(config.native_tools);

	pi.on("tool_call", async (event, ctx) => {
		if (!native.has(event.toolName)) return undefined;
		const input = event.input as Record<string, unknown>;
		const operation = describe(config, event.toolName, input, ctx.cwd);
		let decision: string;
		try {
			decision = await decide(
				config,
				{
					runtime: config.runtime,
					tool: event.toolName,
					call: event.toolCallId,
					target: operation.target,
					cwd: ctx.cwd,
					arguments: input,
				},
				ctx.signal,
			);
		} catch {
			return { block: true, reason: config.messages.unavailable };
		}
		if (decision === config.outcomes.allow) return undefined;
		if (decision === config.outcomes.ask && ctx.hasUI) {
			const approved = await ctx.ui.confirm(operation.title, operation.detail);
			return approved ? undefined : { block: true, reason: config.messages.declined };
		}
		return { block: true, reason: config.messages.denied };
	});

	pi.on("session_start", async () => {
		// Keep whatever is already active (EVY's MCP tools) and add the gated native tools.
		pi.setActiveTools([...new Set([...pi.getActiveTools(), ...config.native_tools])]);
	});
}
