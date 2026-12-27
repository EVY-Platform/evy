// Run with node --test beside evy-hook.ts, with EVY_HOOK_FIXTURES naming config/fixtures/hooks
// (scripts/pi-hook-check.sh does this). Every case in wire.json runs against the real hook, loaded as
// Pi loads it, through a stand-in for Pi's extension API and a stub of EVY's permission route.
import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";
import { after, test } from "node:test";
import hook from "./evy-hook.ts";

assert.ok(process.env.EVY_HOOK_FIXTURES, "EVY_HOOK_FIXTURES names config/fixtures/hooks");
const wire = JSON.parse(fs.readFileSync(join(process.env.EVY_HOOK_FIXTURES, "wire.json"), "utf8"));

const KNOWN = {
	wire: ["about", "path", "environment", "token", "headers", "structured_content", "cases"],
	case: ["name", "unset", "load", "steps"],
	step: ["event", "request", "answer", "expect", "stderr"],
};
function known(what, value) {
	for (const field of Object.keys(value)) assert.ok(KNOWN[what].includes(field), `unknown ${what} field ${field}`);
}

/** The route's stub: answers each request with `answer` and records what it was sent. */
const route = { answer: undefined, seen: [] };
const server = createServer((req, res) => {
	let body = "";
	req.on("data", (chunk) => {
		body += chunk;
	});
	req.on("end", () => {
		route.seen.push({ method: req.method, path: req.url, headers: req.headers, body: JSON.parse(body) });
		const answer = route.answer;
		if (answer === "unreachable") return req.socket.destroy();
		// A request the step does not expect is answered at once: the step then fails, rather than
		// waiting forever on a hook that sets no timeout.
		if (answer === undefined) return res.writeHead(500).end();
		if ("text" in answer) return res.writeHead(answer.status, { "content-type": "text/html" }).end(answer.text);
		res.writeHead(answer.status, { "content-type": "application/json" }).end(JSON.stringify(answer.body));
	});
});
await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
after(() => server.close());
const url = `http://127.0.0.1:${server.address().port}${wire.path}`;

/** Loads the hook as Pi does: the factory gets the extension API. Anything but `on` is a failure. */
function load(unset) {
	process.env[wire.environment.url] = url;
	process.env[wire.environment.token] = wire.token;
	for (const name of unset) delete process.env[name];
	const handlers = new Map();
	const on = (name, handler) => {
		assert.ok(!handlers.has(name), `${name} registered twice`);
		handlers.set(name, handler);
	};
	const pi = new Proxy({ on }, { get: (api, name) => api[name] ?? assert.fail(`the hook used pi.${String(name)}`) });
	try {
		hook(pi);
		assert.deepEqual([...handlers.keys()].sort(), ["session_start", "tool_call", "tool_result"]);
		return handlers;
	} finally {
		for (const name of Object.values(wire.environment))
			assert.equal(process.env[name], undefined, `${name} is still in the environment`);
	}
}

/** Runs `fn`, returning its value and what it wrote to stderr. */
async function capturing(fn) {
	const lines = [];
	const write = process.stderr.write;
	process.stderr.write = (chunk) => lines.push(String(chunk)) > 0;
	try {
		return { value: await fn(), stderr: lines.join("") };
	} finally {
		process.stderr.write = write;
	}
}

async function run(handlers, step) {
	known("step", step);
	const { event } = step;
	const ctx = { cwd: "/", signal: undefined, sessionManager: { getSessionId: () => event.session_id } };
	route.answer = step.answer;
	route.seen = [];
	let call;
	const { value, stderr } = await capturing(async () => {
		switch (event.kind) {
			case "session_start":
				return handlers.get("session_start")({ type: "session_start", reason: "startup" }, ctx);
			case "tool_call":
				call = {
					type: "tool_call",
					toolCallId: event.tool_call_id,
					toolName: event.tool,
					input: structuredClone(event.arguments),
				};
				return handlers.get("tool_call")(call, ctx);
			case "tool_result":
				// Pi fires no tool_result for a call that did not run.
				if (!["ok", "error", "timeout"].includes(event.status)) return undefined;
				return handlers.get("tool_result")(
					{
						type: "tool_result",
						toolCallId: event.tool_call_id,
						toolName: event.tool,
						input: {},
						content: [{ type: "text", text: event.text }],
						isError: event.status !== "ok",
					},
					ctx,
				);
			default:
				assert.fail(`unhandled event ${event.kind}`);
		}
	});

	if (step.request === null) {
		assert.deepEqual(route.seen, []);
	} else {
		assert.equal(route.seen.length, 1);
		const [sent] = route.seen;
		assert.equal(sent.method, "POST");
		assert.equal(sent.path, wire.path);
		for (const [name, expected] of Object.entries(wire.headers)) assert.equal(sent.headers[name], expected);
		assert.deepEqual(sent.body, step.request);
	}
	assert.equal(stderr !== "", step.stderr === true, `stderr: ${stderr}`);
	assert.ok(!stderr.includes(wire.token), "the token reached stderr");
	if (step.stderr && step.answer === "unreachable") assert.match(stderr, / \([A-Z_]+\)\n$/, "no cause");

	if (event.kind !== "tool_call") {
		assert.equal(step.expect, undefined);
		assert.equal(value, undefined);
	} else if (step.expect.outcome === "pass") {
		assert.equal(value, undefined);
		assert.deepEqual(call.input, step.expect.arguments);
	} else {
		assert.equal(step.expect.outcome, "block");
		assert.deepEqual(value, { block: true, reason: step.expect.message });
	}
}

/** The error of a hook that lacks a variable names both. */
const needs = ({ url, token }) => new RegExp(` ${url} and ${token}$`);

known("wire", wire);
for (const scenario of wire.cases) {
	test(scenario.name, async () => {
		known("case", scenario);
		if (scenario.load === "fails") {
			assert.throws(() => load(scenario.unset ?? []), needs(wire.environment));
			assert.deepEqual(scenario.steps, []);
			return;
		}
		assert.equal(scenario.load, undefined);
		const handlers = load(scenario.unset ?? []);
		for (const step of scenario.steps) await run(handlers, step);
	});
}

// pi-mcp-adapter puts an MCP server's whole result in the details; Hermes puts the server's structured
// content in the result text itself, so the wire cases shared with it do not carry this.
test("a completed MCP call reports the server's structured content, and a failed one its text", async () => {
	const handlers = load([]);
	const ctx = { cwd: "/", signal: undefined, sessionManager: { getSessionId: () => "ses-1" } };
	const text = "1: https://example.test/ [selected]";
	const structuredContent = { pages: [{ id: 1, url: "https://example.test/", title: "é", selected: true }] };
	const whole = JSON.stringify({ [wire.structured_content]: structuredContent });
	const report = async (isError, limit, mcpResult) => {
		route.answer = { status: 200, body: { decision: "allow", operation: "op-1", result: limit } };
		await handlers.get("tool_call")({ toolCallId: "call-1", toolName: "list_pages", input: {} }, ctx);
		route.answer = { status: 200, body: {} };
		route.seen = [];
		const content = [{ type: "text", text }];
		const kept = { server: "browser", ...(isError ? { error: "tool_error" } : {}) };
		const details = { ...kept, mcpResult: mcpResult ?? { content, structuredContent } };
		const changed = await handlers.get("tool_result")({ toolCallId: "call-1", content, isError, details }, ctx);
		assert.deepEqual(changed, { details: kept, isError });
		assert.equal(route.seen.length, 1);
		return route.seen[0].body;
	};
	const sent = { verb: "report", operation: "op-1" };
	assert.deepEqual(await report(false, 1000), { ...sent, outcome: "completed", result: whole });
	assert.deepEqual(await report(true, 1000), { ...sent, outcome: "failed", result: text });
	const start = { result: whole.slice(0, 20), truncated: true };
	assert.deepEqual(await report(false, 20), { ...sent, outcome: "completed", ...start });
	assert.deepEqual(await report(false, 0), { ...sent, outcome: "completed" });
	const summary = { omitted: true, structuredContent: { omitted: true, keyCount: 1 } };
	assert.deepEqual(await report(false, 1000, summary), { ...sent, outcome: "completed", result: text });
});

test("an error that only pi-mcp-adapter's details tell is one, and unknown when the call was sent", async () => {
	const ended = async (details, text = "") => {
		const handlers = load([]);
		const ctx = { cwd: "/", signal: undefined, sessionManager: { getSessionId: () => "ses-1" } };
		route.answer = { status: 200, body: { decision: "allow", operation: "op-1", result: 0 } };
		await handlers.get("tool_call")({ toolCallId: "call-1", toolName: "mcp__x__y", input: {} }, ctx);
		route.answer = { status: 200, body: {} };
		route.seen = [];
		const event = { toolCallId: "call-1", content: [{ type: "text", text }], isError: false, details };
		const changed = await handlers.get("tool_result")(event, ctx);
		assert.equal(changed.isError, true);
		return route.seen[0].body.outcome;
	};
	assert.equal(await ended({ error: "call_failed" }, "Failed to call tool: fetch failed"), "unknown");
	assert.equal(await ended({ error: "aborted" }), "unknown");
	const returned = { error: "tool_error", mcpResult: { content: [], isError: true } };
	assert.equal(await ended(returned, "Error: the page timed out"), "failed");
	const unreached = "MCP server is not available (connection refused)";
	assert.equal(await ended({ error: "server_unavailable" }, unreached), "failed");
});

test("an error the tool returned is failed, and an end that may hide a done action is unknown", async () => {
	const ended = async (text, { structuredContent, aborted = false } = {}) => {
		const handlers = load([]);
		const signal = aborted ? AbortSignal.abort() : undefined;
		const ctx = { cwd: "/", signal: undefined, sessionManager: { getSessionId: () => "ses-1" } };
		route.answer = { status: 200, body: { decision: "allow", operation: "op-1", result: 0 } };
		await handlers.get("tool_call")({ toolCallId: "call-1", toolName: "bash", input: {} }, ctx);
		route.answer = { status: 200, body: {} };
		route.seen = [];
		const event = { toolCallId: "call-1", content: [{ type: "text", text }], isError: true, structuredContent };
		await handlers.get("tool_result")(event, { ...ctx, signal });
		return route.seen[0].body.outcome;
	};
	const returned = { structuredContent: { exit_code: 1 } };
	assert.equal(await ended("Command exited with code 1"), "failed");
	assert.equal(await ended("Could not edit file: a.txt. File not found."), "failed");
	assert.equal(await ended("the test timed out\n\nCommand exited with code 1", returned), "failed");
	assert.equal(await ended("", { ...returned, aborted: true }), "failed");
	assert.equal(await ended("Command timed out after 5 seconds"), "unknown");
	assert.equal(await ended("Command aborted"), "unknown");
	assert.equal(await ended("Operation aborted"), "unknown");
	assert.equal(await ended("Command terminated without an exit code"), "unknown");
	assert.equal(await ended("MCP error -32000: Connection closed"), "unknown");
	assert.equal(await ended("anything else", { aborted: true }), "unknown");
});
