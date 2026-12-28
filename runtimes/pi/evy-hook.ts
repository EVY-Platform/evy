// EVY's hook for Pi (the protocol, by example: config/fixtures/hooks/wire.json). Pi runs the tools
// itself, on the arguments the model wrote. The hook knows no tool names, paths or rules: EVY decides.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

// Model-facing: the text of `unavailable` in config/contracts/preflight.json, which owns it.
const FAILED = "EVY could not check this step, so it did not run.";

type Allowed = { operation: string; result: number };
type Ruling = Allowed | { reason: string };

function isObject(value: unknown): value is Record<string, unknown> {
	return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** The host's answer to a check, or undefined when it is not one. */
function ruling(status: number, text: string): Ruling | undefined {
	if (status !== 200) return undefined;
	let answer: unknown;
	try {
		answer = JSON.parse(text);
	} catch {
		return undefined;
	}
	if (!isObject(answer)) return undefined;
	const { decision, reason, operation, result } = answer;
	if (decision === "deny" && typeof reason === "string" && reason !== "") return { reason };
	if (
		decision === "allow" &&
		typeof operation === "string" &&
		operation !== "" &&
		typeof result === "number" &&
		Number.isInteger(result) &&
		result >= 0 &&
		!("arguments" in answer)
	) {
		return { operation, result };
	}
	return undefined;
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** At most `limit` bytes of `text`, cut at a character's start. */
function cut(text: string, limit: number): { result: string; truncated?: true } {
	// A UTF-16 code unit is at least one byte, so the first `limit` units hold the first `limit` bytes.
	const bytes = encoder.encode(text.slice(0, limit));
	if (text.length <= limit && bytes.length <= limit) return { result: text };
	let end = limit;
	while (end > 0 && ((bytes[end] ?? 0) & 0xc0) === 0x80) end--;
	return { result: decoder.decode(bytes.subarray(0, end)), truncated: true };
}

/**
 * Whether a failed call may still have happened: Pi gives the tool's own error and the end of a call it
 * stopped or gave up on the same flag. Only a tool that returned has structured content; of a thrown
 * error the text is all there is. Output that reads like a stop counts as one: a question too many is
 * better than an action done twice.
 */
function unsure(text: string, structured: unknown, aborted: boolean): boolean {
	return structured === undefined && (aborted || /abort|time[d -]*out|without an exit code|connection/i.test(text));
}

// Of pi-mcp-adapter's errors, those of a call it had sent. With the others the tool did not run.
const SENT = ["call_failed", "aborted"];

/** What pi-mcp-adapter says of a call in the result's details, which another tool's do not have. */
function mcpCall(value: unknown): { error?: string; returned: boolean; server: unknown; rest: object } {
	const { mcpResult, ...rest } = isObject(value) ? value : {};
	const returned = isObject(mcpResult);
	return {
		error: typeof rest.error === "string" ? rest.error : undefined,
		returned,
		// The adapter puts a summary in the place of a result over its limit.
		server: returned && mcpResult.omitted !== true ? mcpResult.structuredContent : undefined,
		rest,
	};
}

export default function (pi: ExtensionAPI) {
	const url = process.env.EVY_HOOK_URL;
	const token = process.env.EVY_HOOK_TOKEN;
	// Before anything else: no command Pi starts may inherit them.
	delete process.env.EVY_HOOK_URL;
	delete process.env.EVY_HOOK_TOKEN;
	// Throwing here is what makes `pi` exit instead of running without the hook.
	if (!url || !token) throw new Error("EVY's hook needs EVY_HOOK_URL and EVY_HOOK_TOKEN");
	// By session and tool call id, from an allowed check to its result: the operation and how many
	// bytes of the result EVY wants. EVY refuses an empty id, and an id whose call it still waits
	// for. Pi fires no tool_result for a call that did not run.
	const allowed = new Map<string, { operation: string; result: number }>();
	const key = (session: string, call: string) => JSON.stringify([session, call]);

	const send = async (body: Record<string, unknown>, signal?: AbortSignal) => {
		const response = await fetch(url, {
			method: "POST",
			headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
			body: JSON.stringify(body),
			signal,
		});
		return { status: response.status, text: await response.text() };
	};

	// EVY notices a missing attach or report itself, so a failure here only leaves a line in the log.
	const tell = async (body: Record<string, unknown>) => {
		try {
			const { status } = await send(body);
			if (status !== 200) process.stderr.write(`EVY hook: ${body.verb} answered ${status}\n`);
		} catch (error) {
			// A failed fetch says only "fetch failed"; its cause's code says why.
			const code = error instanceof Error && isObject(error.cause) ? error.cause.code : undefined;
			const why = code === undefined ? "" : ` (${String(code)})`;
			process.stderr.write(`EVY hook: ${body.verb} failed: ${String(error)}${why}\n`);
		}
	};

	pi.on("session_start", async (_event, ctx) => {
		await tell({ verb: "attach", session_id: ctx.sessionManager.getSessionId() });
	});

	pi.on("tool_call", async (event, ctx) => {
		let answer: Ruling | undefined;
		try {
			const { status, text } = await send(
				{
					verb: "check",
					session_id: ctx.sessionManager.getSessionId(),
					tool_call_id: event.toolCallId,
					tool: event.toolName,
					arguments: event.input,
				},
				ctx.signal,
			);
			answer = ruling(status, text);
		} catch {
			answer = undefined;
		}
		// A returned block rather than a throw, so the model sees the same text on both runtimes.
		if (answer === undefined) return { block: true, reason: FAILED };
		if ("reason" in answer) return { block: true, reason: answer.reason };
		allowed.set(key(ctx.sessionManager.getSessionId(), event.toolCallId), {
			operation: answer.operation,
			result: answer.result,
		});
		return undefined;
	});

	pi.on("tool_result", async (event, ctx) => {
		const called = key(ctx.sessionManager.getSessionId(), event.toolCallId);
		const call = allowed.get(called);
		if (!call) return;
		allowed.delete(called);
		const text = () => event.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n");
		const { error, returned, server, rest } = mcpCall(event.details);
		const isError = event.isError || error !== undefined;
		// EVY gets the server's structured content under the name Hermes' results have it by.
		const result = () => (isError || server === undefined ? text() : JSON.stringify({ structuredContent: server }));
		const maybeDone =
			error === undefined
				? unsure(text(), event.structuredContent, ctx.signal?.aborted === true)
				: !returned && SENT.includes(error);
		await tell({
			verb: "report",
			operation: call.operation,
			outcome: !isError ? "completed" : maybeDone ? "unknown" : "failed",
			...(call.result > 0 ? cut(result(), call.result) : {}),
		});
		// The adapter marks only some of its errors as one. Its copy of the server's result was for EVY:
		// the session file already has the content.
		return error !== undefined || returned ? { details: rest, isError } : undefined;
	});
}
