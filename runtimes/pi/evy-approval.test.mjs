// Run with node --test beside evy-approval.ts and a node_modules folder holding Pi's package, with
// EVY_GATE_FIXTURES naming config/fixtures/gates (scripts/pi-gate-check.sh does this, and so does
// live_approvals' pi_publishes_only_complete_writes on the installed Pi).
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import * as fs from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";
import gate, { commandEnvironment, commitWorkspaceFile } from "./evy-approval.ts";

// The gate file's launch-independent part as the host renders it, and the cases both gates answer.
const fixtures = process.env.EVY_GATE_FIXTURES;
assert.ok(fixtures, "EVY_GATE_FIXTURES names config/fixtures/gates");
const rendered = JSON.parse(fs.readFileSync(join(fixtures, "pi.json"), "utf8"));
const shared = JSON.parse(fs.readFileSync(join(fixtures, "cases.json"), "utf8"));

const original = "owner's draft";
const replacement = "A longer replacement with a multibyte character 📝";
const existing = { exists: true, sha256: createHash("sha256").update(original).digest("hex") };
const missing = { exists: false, sha256: null };

function workspace(t) {
	const root = fs.mkdtempSync(join(tmpdir(), "evy-write-"));
	t.after(() => fs.rmSync(root, { recursive: true, force: true }));
	const config = { workspace: root, gate: { messages: { changed: "changed", outside: "outside" } } };
	const path = join(root, "draft");
	return { root, path, write: (seen, writer) => commitWorkspaceFile(config, path, replacement, seen, writer) };
}

for (const seen of [existing, missing]) {
	const operation = seen.exists ? "replace" : "create";
	test(`${operation} completes repeated short writes`, (t) => {
		const { root, path, write } = workspace(t);
		if (seen.exists) fs.writeFileSync(path, original, { mode: 0o600 });
		write(seen, (fd, data, offset, length, position) => fs.writeSync(fd, data, offset, Math.min(2, length), position));
		assert.equal(fs.readFileSync(path, "utf8"), replacement);
		if (seen.exists) assert.equal(fs.statSync(path).mode & 0o777, 0o600);
		assert.deepEqual(fs.readdirSync(root), ["draft"]);
	});

	test(`${operation} leaves no partial file after an error or zero progress`, (t) => {
		const { root, path, write } = workspace(t);
		if (seen.exists) fs.writeFileSync(path, original);
		for (const fail of [
			() => 0,
			() => {
				throw new Error("disk full");
			},
		]) {
			assert.throws(
				() => write(seen, (fd, data, offset) => (offset === 0 ? fs.writeSync(fd, data, 0, 1, 0) : fail())),
				/no progress|disk full/,
			);
			assert.deepEqual(fs.readdirSync(root), seen.exists ? ["draft"] : []);
			if (seen.exists) assert.equal(fs.readFileSync(path, "utf8"), original);
		}
	});

	test(`${operation} preserves an owner edit during the write`, (t) => {
		const { root, path, write } = workspace(t);
		if (seen.exists) fs.writeFileSync(path, original);
		assert.throws(
			() =>
				write(seen, (...args) => {
					fs.writeFileSync(path, "newer");
					return fs.writeSync(...args);
				}),
			/changed/,
		);
		assert.equal(fs.readFileSync(path, "utf8"), "newer");
		assert.deepEqual(fs.readdirSync(root), ["draft"]);
	});
}

test("refuses links and vanished replacements without creating a file", (t) => {
	const { root, path, write } = workspace(t);
	const owner = join(root, "original");
	fs.writeFileSync(owner, original);
	assert.throws(() => write(existing), /changed/);
	fs.symlinkSync(owner, path);
	assert.throws(() => write(existing), /outside/);
	fs.unlinkSync(path);
	fs.linkSync(owner, path);
	assert.throws(() => write(existing), /outside/);
	assert.equal(fs.readFileSync(owner, "utf8"), original);
	assert.equal(fs.readFileSync(path, "utf8"), original);
});

test("a command's environment is the owner's, without Pi's own variables, with the launch's mark", () => {
	const commands = {
		set: { HOME: "/owner", PATH: "/owner/bin" },
		unset: ["EVY_GATE_CONFIG", "NODE_ENV"],
		unset_prefixes: ["PI_"],
	};
	const base = {
		HOME: "/evy/pi",
		PATH: "/pi/bin",
		LANG: "C",
		PI_OFFLINE: "1",
		NODE_ENV: "production",
		EVY_GATE_CONFIG: "/gate.json",
	};
	assert.deepEqual(commandEnvironment({ commands }, base), { HOME: "/owner", PATH: "/owner/bin", LANG: "C" });
	const mark = { variable: "EVY_COMMAND_MARK", value: "launch", prefix: "" };
	assert.deepEqual(commandEnvironment({ commands: { ...commands, mark } }, base), {
		HOME: "/owner",
		PATH: "/owner/bin",
		LANG: "C",
		EVY_COMMAND_MARK: "launch",
	});
});

/** The real gate against a stand-in for EVY that lets everything through and records each verb.
 * `extra` adds to the gate file. Its texts are their own names unless `extra` says otherwise.
 * `sealed` is whether the gate's folder is read-only, as a launch leaves it. */
async function startGate(t, extra = {}, duringRequest = () => {}, sealed = true) {
	const root = fs.mkdtempSync(join(tmpdir(), "evy-shell-"));
	const workspace = join(root, "workspace");
	const home = join(root, "home");
	const policy = join(root, "policy");
	for (const dir of [workspace, home, policy]) fs.mkdirSync(dir);
	const markFile = join(root, "commands.mark");
	fs.writeFileSync(markFile, "launch");
	const mark = { variable: "EVY_COMMAND_MARK", value: "launch", prefix: `exec 9<'${markFile}' || exit 126\n` };
	const verbs = [];
	const server = createServer((request, response) => {
		let body = "";
		request.on("data", (chunk) => (body += chunk));
		request.on("end", () => {
			const message = JSON.parse(body);
			verbs.push(message);
			duringRequest(message);
			const answer =
				message.verb === "prepare"
					? { decision: "proceed", operation: "op", permit: "permit" }
					: message.verb === "claim"
						? { ok: true }
						: {};
			response.setHeader("content-type", "application/json");
			response.end(JSON.stringify(answer));
		});
	});
	await new Promise((done) => server.listen(0, "127.0.0.1", done));
	const config = {
		url: `http://127.0.0.1:${server.address().port}/`,
		authorization: "Bearer test",
		protocol: rendered.protocol,
		timeouts_ms: { prepare: 5000, call: 5000 },
		workspace,
		policy_dir: policy,
		tools: ["bash"],
		commands: {
			set: { HOME: home, PATH: process.env.PATH },
			unset: ["EVY_GATE_CONFIG"],
			unset_prefixes: ["PI_"],
			mark,
		},
		blocked: [],
		gate: {
			...rendered.gate,
			messages: Object.fromEntries(Object.keys(rendered.gate.messages).map((name) => [name, name])),
		},
		...extra,
	};
	const file = join(policy, "gate.json");
	fs.writeFileSync(file, JSON.stringify(config));
	if (sealed) fs.chmodSync(policy, 0o500);
	const previous = process.env.EVY_GATE_CONFIG;
	process.env.EVY_GATE_CONFIG = file;
	process.env.PI_RUNTIME_ONLY = "1";
	const tools = new Map();
	const hooks = new Map();
	const servers = [];
	gate({
		registerTool: (tool) => tools.set(tool.name, tool),
		on: (event, handler) => hooks.set(event, handler),
		getActiveTools: () => [],
		setActiveTools: () => {},
		// Records which hooks were in place when the server was registered.
		registerMcpServer: (name, server) => servers.push({ name, server, hooks: [...hooks.keys()] }),
	});
	t.after(() => {
		server.close();
		process.env.EVY_GATE_CONFIG = previous;
		delete process.env.PI_RUNTIME_ONLY;
		fs.chmodSync(policy, 0o700);
		fs.rmSync(root, { recursive: true, force: true });
	});
	const ctx = { cwd: root, signal: undefined, sessionManager: { getSessionId: () => "session" } };
	return { workspace, home, verbs, tools, hooks, servers, ctx, markFile };
}

async function shellGate(t) {
	const { workspace, home, verbs, tools, hooks, ctx, markFile } = await startGate(t);
	/** Pi's order: the `tool_call` hook with what the model asked, then the tool with `params`. */
	const call = async (id, asked, params = asked) => {
		const blocked = await hooks.get("tool_call")({ toolName: "bash", toolCallId: id, input: asked }, ctx);
		if (blocked) return { blocked };
		try {
			return { result: await tools.get("bash").execute(id, params, undefined, undefined, ctx) };
		} catch (error) {
			return { error: error.message };
		}
	};
	return { workspace, home, verbs, call, markFile };
}

test("a command EVY checked runs in the workspace as the owner, and is claimed first", async (t) => {
	const { workspace, home, verbs, call } = await shellGate(t);
	const { result } = await call("c1", { command: 'pwd; echo "$HOME"; env > env.txt' });
	const [cwd, seenHome] = result.content[0].text.trim().split("\n");
	assert.equal(fs.realpathSync(cwd), fs.realpathSync(workspace));
	assert.equal(seenHome, home);
	const env = fs.readFileSync(join(workspace, "env.txt"), "utf8");
	assert.doesNotMatch(env, /^(PI_|EVY_GATE_CONFIG=)/m);
	assert.deepEqual(
		verbs.map((v) => v.verb),
		["prepare", "claim", "complete"],
	);
	// The workspace by its real path (on macOS the temporary folder is under the `/var` link).
	assert.equal(verbs[0].cwd, fs.realpathSync(workspace));
	assert.equal(verbs[2].outcome, "completed");
});

test("a command carries the launch's mark, which EVY does not claim", async (t) => {
	const { workspace, verbs, call, markFile } = await shellGate(t);
	const command = "printf '%s' \"$EVY_COMMAND_MARK\" > mark.txt; ls /dev/fd > fds.txt";
	await call("c3", { command });
	assert.equal(fs.readFileSync(join(workspace, "mark.txt"), "utf8"), "launch");
	assert.ok(fs.readFileSync(join(workspace, "fds.txt"), "utf8").split("\n").includes("9"));
	assert.equal(verbs[1].arguments.command, command);
	fs.rmSync(markFile);
	await call("c4", { command: "touch unmarked" });
	assert.equal(fs.existsSync(join(workspace, "unmarked")), false);
});

test("a command that differs from the one EVY checked does not run", async (t) => {
	const { workspace, verbs, call } = await shellGate(t);
	const { error } = await call("c2", { command: "echo checked > marker" }, { command: "echo other > marker" });
	assert.match(error, /different/);
	assert.equal(fs.existsSync(join(workspace, "marker")), false);
	assert.deepEqual(
		verbs.map((v) => v.verb),
		["prepare"],
	);
});

/** The gate on a workspace named through a link above it, as EVY's data folder under `/tmp` is on
 * macOS: the gate file names `<link>/workspace`, Pi's session folder is the real path. */
async function linkedGate(t, cwd = "real", duringRequest) {
	const top = fs.realpathSync(fs.mkdtempSync(join(tmpdir(), "evy-linked-")));
	t.after(() => fs.rmSync(top, { recursive: true, force: true }));
	const data = join(top, "data");
	fs.mkdirSync(join(data, "workspace"), { recursive: true });
	fs.symlinkSync(data, join(top, "link"));
	const real = join(data, "workspace");
	const named = join(top, "link", "workspace");
	const outside = join(top, "outside");
	fs.mkdirSync(outside);
	const gate = await startGate(t, { workspace: named, tools: ["read", "write"] }, duringRequest);
	gate.ctx.cwd = cwd === "real" ? real : named;
	const call = async (id, tool, input) => {
		const blocked = await gate.hooks.get("tool_call")({ toolName: tool, toolCallId: id, input }, gate.ctx);
		if (blocked) return { blocked };
		try {
			return { result: await gate.tools.get(tool).execute(id, input, undefined, undefined, gate.ctx) };
		} catch (error) {
			return { error: error.message };
		}
	};
	return { ...gate, real, named, outside, call };
}

test("a write completes only after publication", async (t) => {
	const published = [];
	const { real, verbs, call } = await linkedGate(t, "real", (message) => {
		if (message.verb === "complete") published.push(fs.readFileSync(path, "utf8"));
	});
	const path = join(real, "notes.md");
	const { result, blocked, error } = await call("w1", "write", { path: "notes.md", content: replacement });
	assert.ok(result);
	assert.deepEqual({ blocked, error }, { blocked: undefined, error: undefined });
	assert.deepEqual(
		verbs.map(({ verb }) => verb),
		["prepare", "claim", "complete"],
	);
	assert.equal(verbs[2].outcome, "completed");
	assert.deepEqual(published, [replacement]);
});

test("a failed publication after claim reports an unknown outcome and preserves the owner file", async (t) => {
	const { real, verbs, call } = await linkedGate(t, "real", (message) => {
		if (message.verb === "claim") fs.writeFileSync(path, original);
	});
	const path = join(real, "notes.md");
	const { result, blocked, error } = await call("w1", "write", { path: "notes.md", content: replacement });
	assert.deepEqual({ result, blocked, error }, { result: undefined, blocked: undefined, error: "changed" });
	assert.deepEqual(
		verbs.map(({ verb }) => verb),
		["prepare", "claim", "complete"],
	);
	assert.equal(verbs[2].outcome, "unknown");
	assert.deepEqual(fs.readdirSync(real), ["notes.md"]);
	assert.equal(fs.readFileSync(path, "utf8"), original);
});

for (const cwd of ["real", "named"]) {
	test(`a workspace under a link takes relative and absolute paths (session folder: ${cwd} path)`, async (t) => {
		const { real, named, verbs, call } = await linkedGate(t, cwd);
		const session = cwd === "real" ? real : named;
		const relative = await call("w1", "write", { path: "notes.md", content: "relative" });
		assert.deepEqual({ ...relative, result: undefined }, { result: undefined }, JSON.stringify(relative));
		assert.equal(fs.readFileSync(join(real, "notes.md"), "utf8"), "relative");
		const prepared = verbs.find((v) => v.verb === "prepare");
		assert.equal(prepared.cwd, session);
		assert.equal(prepared.arguments.path, join(session, "notes.md"));
		for (const [i, root] of [real, named].entries()) {
			const path = join(root, `absolute-${i}.md`);
			const { blocked, error } = await call(`w${i + 2}`, "write", { path, content: "absolute" });
			assert.deepEqual({ blocked, error }, { blocked: undefined, error: undefined });
			assert.equal(fs.readFileSync(join(real, `absolute-${i}.md`), "utf8"), "absolute");
		}
		const { result } = await call("r1", "read", { path: "notes.md" });
		assert.match(result.content[0].text, /relative/);
	});
}

test("a workspace under a link still refuses links out of it and climbs past it", async (t) => {
	const { real, outside, verbs, call } = await linkedGate(t);
	fs.writeFileSync(join(outside, "secret"), "secret");
	fs.symlinkSync(outside, join(real, "out"));
	fs.symlinkSync(join(outside, "secret"), join(real, "secret"));
	for (const [id, tool, path] of [
		["x1", "write", "out/planted"],
		["x2", "read", "secret"],
		["x3", "read", "out/secret"],
		["x4", "write", "../../outside/planted"],
		["x5", "read", join(real, "..", "..", "outside", "secret")],
	]) {
		const { blocked, error, result } = await call(id, tool, { path, content: "planted" });
		const refused = blocked?.reason ?? error ?? "";
		assert.match(refused, /outside/, `${tool} ${path}: ${JSON.stringify(result)}`);
	}
	assert.deepEqual(fs.readdirSync(outside), ["secret"]);
	assert.equal(fs.readFileSync(join(outside, "secret"), "utf8"), "secret");
	assert.ok(!verbs.some((v) => v.verb === "claim"), "a refused call was claimed");
});

const BROWSER = "mcp__chrome_devtools__";
const browserSection = {
	server: {
		name: "chrome-devtools",
		tools_prefix: BROWSER,
		command: "/node",
		args: ["server.js", "--autoConnect"],
		env: { CHROME_DEVTOOLS_MCP_NO_UPDATE_CHECKS: "1" },
		first_step: "first step",
		unreachable: ["Could not connect"],
	},
	tools: [`${BROWSER}list_pages`, `${BROWSER}evaluate_script`],
	reply_tools: [`${BROWSER}list_pages`],
	reply_chars: 16,
};

/** Pi's order for an MCP tool: the `tool_call` hook, the server's result, the `tool_result` hook. */
async function browserGate(t) {
	const gate = await startGate(t, { tools: [], browser: browserSection });
	const call = async (id, tool, input, content, isError = false) => {
		const blocked = await gate.hooks.get("tool_call")({ toolName: tool, toolCallId: id, input }, gate.ctx);
		if (blocked) return { blocked };
		const changed = await gate.hooks.get("tool_result")(
			{ toolName: tool, toolCallId: id, input, content, isError },
			gate.ctx,
		);
		return { content: changed?.content ?? content };
	};
	return { ...gate, call };
}

test("the gate starts the browser's server itself, after its hooks", async (t) => {
	const { servers } = await browserGate(t);
	assert.equal(servers.length, 1);
	const { name, server, hooks } = servers[0];
	assert.equal(name, browserSection.server.name);
	assert.deepEqual(server, {
		command: "/node",
		args: ["server.js", "--autoConnect"],
		env: browserSection.server.env,
		exposure: "direct",
	});
	assert.ok(hooks.includes("tool_call") && hooks.includes("tool_result"));
});

test("without a browser section no server is started", async (t) => {
	const { servers } = await startGate(t);
	assert.deepEqual(servers, []);
});

test("a browser tool is asked about and claimed before it runs, and its page list reported", async (t) => {
	const { verbs, call } = await browserGate(t);
	const list = "## Pages\n1: about:blank [selected]";
	const { blocked, content } = await call("b1", `${BROWSER}list_pages`, {}, [{ type: "text", text: list }]);
	assert.equal(blocked, undefined);
	assert.deepEqual(content, [{ type: "text", text: list }]);
	assert.deepEqual(
		verbs.map((v) => v.verb),
		["prepare", "claim", "complete"],
	);
	assert.equal(verbs[0].tool, `${BROWSER}list_pages`);
	assert.deepEqual(verbs[1].arguments, {});
	assert.equal(verbs[2].outcome, "completed");
	assert.equal(verbs[2].reply, list.slice(0, 16));
});

test("a browser step whose reply lists no pages reports no reply", async (t) => {
	const { verbs, call } = await browserGate(t);
	const input = { pageId: 1, function: "() => document.title" };
	await call("b2", `${BROWSER}evaluate_script`, input, [{ type: "text", text: "Script ran" }]);
	assert.deepEqual(verbs[0].arguments, input);
	assert.equal("reply" in verbs[2], false);
});

test("a browser tool the group does not list is blocked without asking", async (t) => {
	const { verbs, call } = await browserGate(t);
	const { blocked } = await call("b3", `${BROWSER}unlisted`, {}, []);
	assert.deepEqual(blocked, { block: true, reason: "not_enabled" });
	assert.deepEqual(verbs, []);
});

test("an unreachable browser gains the owner's first step", async (t) => {
	const { verbs, call } = await browserGate(t);
	const error = [{ type: "text", text: "Could not connect to Chrome in /profile." }];
	const { content } = await call("b4", `${BROWSER}list_pages`, {}, error, true);
	assert.deepEqual(content, [...error, { type: "text", text: "first step" }]);
	assert.equal(verbs[2].outcome, "unknown");
});

for (const c of shared.cases) {
	test(`shared case: ${c.name}`, async (t) => {
		const messages = rendered.gate.messages;
		const { workspace, verbs, tools, hooks, ctx } = await startGate(
			t,
			{ tools: rendered.tools, blocked: rendered.blocked, gate: rendered.gate },
			() => {},
			c.gate !== "writable",
		);
		const real = fs.realpathSync(workspace);
		const outside = join(dirname(real), "outside");
		fs.mkdirSync(outside);
		const placed = (text) => text.replace("{workspace}", real).replace("{outside}", outside);
		for (const [root, files] of [
			[real, shared.layout.files],
			[outside, shared.layout.outside],
		]) {
			for (const [name, text] of Object.entries(files)) {
				fs.mkdirSync(dirname(join(root, name)), { recursive: true });
				fs.writeFileSync(join(root, name), text);
			}
		}
		for (const [name, target] of Object.entries(shared.layout.links)) fs.symlinkSync(placed(target), join(real, name));

		const tool = c.tool === "evy" ? "mcp__evy__evy_time" : shared.tools.pi[c.tool];
		const input = c.path === undefined ? {} : { path: placed(c.path) };
		const session = { ...ctx, cwd: real };
		const blocked = await hooks.get("tool_call")({ toolName: tool, toolCallId: "c", input }, session);
		let refused = blocked?.reason;
		let ran = false;
		if (!blocked && tools.has(tool)) {
			try {
				await tools.get(tool).execute("c", input, undefined, undefined, session);
				ran = true;
			} catch (error) {
				refused = error.message;
			}
		}
		if (c.refused) assert.equal(refused, messages[c.refused]);
		if (c.runs) {
			assert.deepEqual({ refused, ran }, { refused: undefined, ran: true });
			assert.equal(verbs.find((v) => v.verb === "prepare").arguments.path, join(real, c.runs));
		}
		if (c.passes) assert.equal(blocked, undefined);
		if (c.asked === false) assert.deepEqual(verbs, []);
	});
}
