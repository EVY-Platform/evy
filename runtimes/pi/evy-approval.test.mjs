// Run with node --test beside evy-approval.ts and a node_modules link to the installed Pi's packages
// (live_approvals' pi_publishes_only_complete_writes does this).
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import * as fs from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import gate, { commandEnvironment, commitWorkspaceFile } from "./evy-approval.ts";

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
	test(operation + " completes repeated short writes", t => {
		const { root, path, write } = workspace(t);
		if (seen.exists) fs.writeFileSync(path, original, { mode: 0o600 });
		write(seen, (fd, data, offset, length, position) =>
			fs.writeSync(fd, data, offset, Math.min(2, length), position));
		assert.equal(fs.readFileSync(path, "utf8"), replacement);
		if (seen.exists) assert.equal(fs.statSync(path).mode & 0o777, 0o600);
		assert.deepEqual(fs.readdirSync(root), ["draft"]);
	});

	test(operation + " leaves no partial file after an error or zero progress", t => {
		const { root, path, write } = workspace(t);
		if (seen.exists) fs.writeFileSync(path, original);
		for (const fail of [() => 0, () => { throw new Error("disk full"); }]) {
			assert.throws(() => write(seen, (fd, data, offset) =>
				offset === 0 ? fs.writeSync(fd, data, 0, 1, 0) : fail()), /no progress|disk full/);
			assert.deepEqual(fs.readdirSync(root), seen.exists ? ["draft"] : []);
			if (seen.exists) assert.equal(fs.readFileSync(path, "utf8"), original);
		}
	});

	test(operation + " preserves an owner edit during the write", t => {
		const { root, path, write } = workspace(t);
		if (seen.exists) fs.writeFileSync(path, original);
		assert.throws(() => write(seen, (...args) => {
			fs.writeFileSync(path, "newer");
			return fs.writeSync(...args);
		}), /changed/);
		assert.equal(fs.readFileSync(path, "utf8"), "newer");
		assert.deepEqual(fs.readdirSync(root), ["draft"]);
	});
}

test("refuses links and vanished replacements without creating a file", t => {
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

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

test("a command's environment is the owner's, without Pi's own variables", () => {
	const config = { commands: { set: { HOME: "/owner", PATH: "/owner/bin" }, unset: ["EVY_GATE_CONFIG", "NODE_ENV"], unset_prefixes: ["PI_"] } };
	const env = commandEnvironment(config, {
		HOME: "/evy/pi", PATH: "/pi/bin", LANG: "C", PI_OFFLINE: "1", NODE_ENV: "production", EVY_GATE_CONFIG: "/gate.json",
	});
	assert.deepEqual(env, { HOME: "/owner", PATH: "/owner/bin", LANG: "C" });
});

/** The real gate against a stand-in for EVY that lets everything through and records each verb. */
async function shellGate(t) {
	const root = fs.mkdtempSync(join(tmpdir(), "evy-shell-"));
	const workspace = join(root, "workspace");
	const home = join(root, "home");
	const policy = join(root, "policy");
	for (const dir of [workspace, home, policy]) fs.mkdirSync(dir);
	const verbs = [];
	const server = createServer((request, response) => {
		let body = "";
		request.on("data", (chunk) => (body += chunk));
		request.on("end", () => {
			const message = JSON.parse(body);
			verbs.push(message);
			const answer = message.verb === "prepare" ? { decision: "proceed", operation: "op", permit: "permit" }
				: message.verb === "claim" ? { ok: true } : {};
			response.setHeader("content-type", "application/json");
			response.end(JSON.stringify(answer));
		});
	});
	await new Promise((done) => server.listen(0, "127.0.0.1", done));
	const config = {
		runtime: "pi",
		url: `http://127.0.0.1:${server.address().port}/`,
		authorization: "Bearer test",
		protocol: {
			version: 1, version_field: "version", verb_field: "verb",
			verbs: { prepare: "prepare", claim: "claim", complete: "complete" },
			outcomes: { completed: "completed", failed: "failed", unknown: "unknown" },
			unavailable_reasons: ["unavailable"],
		},
		timeouts_ms: { prepare: 5000, call: 5000 },
		workspace,
		policy_dir: policy,
		tools: ["bash"],
		commands: { set: { HOME: home, PATH: process.env.PATH }, unset: ["EVY_GATE_CONFIG"], unset_prefixes: ["PI_"] },
		blocked: [],
		gate: {
			decision_field: "decision", proceed: "proceed", claimed_field: "ok", reason_field: "reason",
			operation_field: "operation", permit_field: "permit",
			argument_keys: { path: "path", cwd: "cwd", command: "command", target: "evy_target" },
			messages: { denied: "denied", unavailable: "unavailable", outside: "outside", changed: "changed", different: "different", not_enabled: "not_enabled" },
		},
	};
	const file = join(policy, "gate.json");
	fs.writeFileSync(file, JSON.stringify(config));
	fs.chmodSync(policy, 0o500);
	const previous = process.env.EVY_GATE_CONFIG;
	process.env.EVY_GATE_CONFIG = file;
	process.env.PI_RUNTIME_ONLY = "1";
	const tools = new Map();
	const hooks = new Map();
	gate({
		registerTool: (tool) => tools.set(tool.name, tool),
		on: (event, handler) => hooks.set(event, handler),
		getActiveTools: () => [],
		setActiveTools: () => {},
	});
	t.after(() => {
		server.close();
		process.env.EVY_GATE_CONFIG = previous;
		delete process.env.PI_RUNTIME_ONLY;
		fs.chmodSync(policy, 0o700);
		fs.rmSync(root, { recursive: true, force: true });
	});
	const ctx = { cwd: root, signal: undefined, sessionManager: { getSessionId: () => "session" } };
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
	return { workspace, home, verbs, call };
}

test("a command EVY checked runs in the workspace as the owner, and is claimed first", async (t) => {
	const { workspace, home, verbs, call } = await shellGate(t);
	const { result } = await call("c1", { command: "pwd; echo \"$HOME\"; env > env.txt" });
	const [cwd, seenHome] = result.content[0].text.trim().split("\n");
	assert.equal(fs.realpathSync(cwd), fs.realpathSync(workspace));
	assert.equal(seenHome, home);
	const env = fs.readFileSync(join(workspace, "env.txt"), "utf8");
	assert.doesNotMatch(env, /^(PI_|EVY_GATE_CONFIG=)/m);
	assert.deepEqual(verbs.map((v) => v.verb), ["prepare", "claim", "complete"]);
	assert.equal(verbs[0].cwd, workspace);
	assert.equal(verbs[2].outcome, "completed");
});

test("a command that differs from the one EVY checked does not run", async (t) => {
	const { workspace, verbs, call } = await shellGate(t);
	const { error } = await call("c2", { command: "echo checked > marker" }, { command: "echo other > marker" });
	assert.match(error, /different/);
	assert.equal(fs.existsSync(join(workspace, "marker")), false);
	assert.deepEqual(verbs.map((v) => v.verb), ["prepare"]);
});
