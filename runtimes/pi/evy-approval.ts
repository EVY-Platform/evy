/**
 * EVY's gate for Pi's native tools. The host stages this file read-only, outside both of Pi's
 * writable folders, and names it in the managed profile only while a native tool group is on and
 * the staged copy matches the digest EVY packaged.
 *
 * Fail closed by construction:
 *
 * - The profile keeps `defaultTools: []`. Native tools exist only because this extension
 *   activates them on `session_start`, after its `tool_call` hook is installed. A missing or
 *   unreadable gate file, or a policy directory Pi could write to, leaves Pi with EVY's MCP tools
 *   alone: the extension then activates nothing (a throw at load would stop Pi, and chat with it).
 * - Every call of an enabled tool asks EVY first (`prepare`, with the resolved absolute path, the
 *   working directory and, for a change, the version of the file it would change). Anything but
 *   `proceed` blocks the call. A built-in tool that is not enabled is blocked without asking.
 * - The enabled tools are EVY's own copies of Pi's tools: the same definitions with file
 *   operations that stay inside the workspace. Each opens its target one component at a time
 *   without following a link, checks where the open file really is, and only then `claim`s the
 *   operation with the arguments it is about to use: the path, the content and the file's version
 *   at that moment. A write finishes in a temporary file in that same directory and replaces the
 *   target only after every byte is written and the version still matches, so a short write leaves
 *   the original in place. A refused claim, or arguments that differ from what EVY checked (a file
 *   that changed since `prepare`), stops the call before its effect. `complete` reports the outcome.
 * - Commands (`bash`) ask EVY the same way, with the command and the workspace as the working
 *   directory. EVY's own copy of Pi's `bash` claims the command it is about to run, exactly as
 *   checked, and only then starts it: in the workspace, as the owner (the owner's `HOME` and
 *   `PATH`, none of Pi's own variables or this gate's), never in Pi's own home. Every command
 *   carries this launch's mark (`commands.mark`: one variable, and the mark file its shell holds
 *   open), and so does everything it starts. Stop ends the running command and what it started in
 *   its group; a process it left running (a server started with `&`) keeps running until the
 *   runtime stops, when EVY ends every marked process. In Phase 1 a command can reach whatever the
 *   owner can: EVY's check is information about what it touches, not a boundary.
 * - The browser tools (when their group is on) are the tools of the browser's own MCP server,
 *   which this gate registers itself, after its hooks: without a usable gate there is no browser
 *   server. Every call of one asks EVY (`prepare`, with the call's own arguments) and claims those
 *   same arguments before the server runs it; a tool with the server's prefix that the group does
 *   not list is blocked. When the result arrives the gate reports it (`complete`), with the reply
 *   text of the tools whose reply lists the open pages, so EVY knows each page's address. When the
 *   server could not reach the browser, the result gains the one step the owner takes, in plain
 *   words, for the agent to pass on.
 *
 * Everything the gate needs (endpoint, credential, protocol names, tools, texts) is in the JSON
 * file the host writes beside it for this launch; `EVY_GATE_CONFIG` names that file.
 */
import { createHash } from "node:crypto";
import * as fs from "node:fs";
import { homedir } from "node:os";
import { basename, isAbsolute, join, resolve, sep } from "node:path";

import {
	type AgentToolUpdateCallback,
	type BashOperations,
	createBashToolDefinition,
	createEditToolDefinition,
	createLocalBashOperations,
	createReadToolDefinition,
	createWriteToolDefinition,
	type ExtensionAPI,
	type ExtensionToolContext,
} from "@earendil-works/pi-coding-agent";

type Messages = Record<"denied" | "unavailable" | "outside" | "changed" | "different" | "not_enabled", string>;

type Config = {
	url: string;
	authorization: string;
	protocol: {
		version: number;
		version_field: string;
		verb_field: string;
		verbs: { prepare: string; claim: string; complete: string };
		outcomes: { completed: string; failed: string; unknown: string };
		unavailable_reasons: string[];
	};
	timeouts_ms: { prepare: number; call: number };
	/** The workspace. At load it becomes its real path; the name the host gave stays in `named`. */
	workspace: string;
	named?: string;
	policy_dir: string;
	tools: string[];
	/** How a command runs: the owner's own variables, Pi's, which it does not see, and this
	 * launch's mark: a variable, and shell text that holds the mark file open. */
	commands: {
		set: Record<string, string>;
		unset: string[];
		unset_prefixes: string[];
		mark?: { variable: string; value: string; prefix: string };
	};
	blocked: string[];
	/** The browser tools, when their group is on. */
	browser?: {
		server: {
			name: string;
			tools_prefix: string;
			command: string;
			args: string[];
			env: Record<string, string>;
			first_step: string;
			unreachable: string[];
		};
		tools: string[];
		reply_tools: string[];
		reply_chars: number;
	};
	gate: {
		decision_field: string;
		proceed: string;
		claimed_field: string;
		reason_field: string;
		operation_field: string;
		permit_field: string;
		argument_keys: { path: string; command: string; target: string };
		messages: Messages;
	};
};

/** A call EVY let through `prepare`: what it checked, and the permit to claim it with. */
type Prepared = { tool: string; arguments: Record<string, unknown>; operation: string; permit: string };

/** A refusal whose text the model sees as the call's result. */
class Refused extends Error {}

function loadConfig(): Config {
	const path = process.env.EVY_GATE_CONFIG;
	if (!path) throw new Error("EVY_GATE_CONFIG is not set");
	const config = JSON.parse(fs.readFileSync(path, "utf8")) as Config;
	// The gate and its credential must be out of reach of everything the gate checks.
	let writable = true;
	try {
		fs.accessSync(config.policy_dir, fs.constants.W_OK);
	} catch {
		writable = false;
	}
	if (writable) throw new Error(`${config.policy_dir} is writable`);
	// The workspace by its real path, which every open descriptor reports. The name the host gave
	// may pass through a link above it (a data folder under `/tmp` on macOS, where `/tmp` is a link)
	// and Pi's session folder may be either name: a path below either is the same workspace file.
	// A missing workspace stops the gate here.
	config.named = resolve(config.workspace);
	config.workspace = fs.realpathSync(config.workspace);
	return config;
}

// ---------------------------------------------------------------------------------------------
// The permission route
// ---------------------------------------------------------------------------------------------

async function ask(
	config: Config,
	verb: string,
	fields: Record<string, unknown>,
	timeout: number,
	signal?: AbortSignal,
): Promise<Record<string, unknown>> {
	const p = config.protocol;
	const limit = AbortSignal.timeout(timeout);
	const response = await fetch(config.url, {
		method: "POST",
		headers: { "content-type": "application/json", authorization: config.authorization },
		body: JSON.stringify({ [p.version_field]: p.version, [p.verb_field]: verb, ...fields }),
		signal: signal ? AbortSignal.any([signal, limit]) : limit,
	});
	if (!response.ok) throw new Error(`EVY answered ${response.status}`);
	const answer = (await response.json()) as unknown;
	if (typeof answer !== "object" || answer === null) throw new Error("EVY sent no answer");
	return answer as Record<string, unknown>;
}

/** The text for a refusal EVY explained with `reason`. */
function refusal(config: Config, reason: unknown): string {
	const m = config.gate.messages;
	return typeof reason === "string" && config.protocol.unavailable_reasons.includes(reason) ? m.unavailable : m.denied;
}

/** Arguments compared as EVY compares them: the same JSON. */
function same(a: unknown, b: unknown): boolean {
	return JSON.stringify(a) === JSON.stringify(b);
}

// ---------------------------------------------------------------------------------------------
// Workspace confinement
// ---------------------------------------------------------------------------------------------

const C = fs.constants;

/** The path Pi's own tools resolve: `@` and `~` handled, relative to `cwd`. */
function resolveLike(raw: string, cwd: string): string {
	let path = raw.trim();
	if (path.startsWith("@")) path = path.slice(1);
	if (path === "~") path = homedir();
	else if (path.startsWith("~/")) path = join(homedir(), path.slice(2));
	return isAbsolute(path) ? resolve(path) : resolve(cwd, path);
}

/**
 * Path components of `absolute` below the workspace root, named by its real path or by the name
 * the host gave, or a refusal if it is not inside. The components are then opened from the real
 * root one at a time without following a link, wherever that name points by then.
 */
function components(config: Config, absolute: string): string[] {
	const path = resolve(absolute);
	for (const root of new Set([resolve(config.workspace), config.named ?? resolve(config.workspace)])) {
		if (path === root) return [];
		if (path.startsWith(root + sep)) return path.slice(root.length + 1).split(sep);
	}
	throw new Refused(config.gate.messages.outside);
}

/** macOS has no `/proc`: there a name is looked up in a directory through `/.vol/<dev>/<inode>`. */
const darwin = process.platform === "darwin";

/**
 * Where an open descriptor really is. `expected` is the plain path it was reached by. On Linux
 * `/proc` says where the descriptor is. On macOS, where Node cannot ask, the descriptor counts
 * as at `expected` only while that path still names the same file; otherwise it is nowhere.
 */
function located(fd: number, expected: string): string {
	if (!darwin) return fs.readlinkSync(`/proc/self/fd/${fd}`);
	const actual = fs.fstatSync(fd, { bigint: true });
	const named = fs.lstatSync(expected, { bigint: true, throwIfNoEntry: false });
	if (!named || named.dev !== actual.dev || named.ino !== actual.ino) return "";
	return fs.realpathSync.native(expected);
}

function insideRoot(config: Config, actual: string): boolean {
	const root = fs.realpathSync(config.workspace);
	return actual === root || actual.startsWith(root + sep);
}

/** `name` inside the open directory `dir`, never through a link in the last component. */
function at(dir: number, name: string): string {
	if (!darwin) return `/proc/self/fd/${dir}/${name}`;
	const { dev, ino } = fs.fstatSync(dir, { bigint: true });
	return `/.vol/${dev}/${ino}/${name}`;
}

/**
 * Opens the directory that holds `absolute` inside the workspace, walking one component at a time
 * without following links. With `create`, missing directories are made on the way.
 * Returns the directory, its plain path and the last component, or `undefined` when a parent is
 * missing.
 */
function openParent(
	config: Config,
	absolute: string,
	create: boolean,
): { dir: number; path: string; leaf: string } | undefined {
	const parts = components(config, absolute);
	const leaf = parts.pop();
	if (leaf === undefined) throw new Refused(config.gate.messages.outside);
	const path = join(resolve(config.workspace), ...parts);
	let dir = fs.openSync(config.workspace, C.O_RDONLY | C.O_DIRECTORY);
	try {
		for (const part of parts) {
			if (part === "" || part === "." || part === "..") throw new Refused(config.gate.messages.outside);
			let next: number;
			try {
				next = fs.openSync(at(dir, part), C.O_RDONLY | C.O_DIRECTORY | C.O_NOFOLLOW);
			} catch (error) {
				const code = (error as NodeJS.ErrnoException).code;
				if (code === "ENOENT" && create) {
					fs.mkdirSync(at(dir, part));
					next = fs.openSync(at(dir, part), C.O_RDONLY | C.O_DIRECTORY | C.O_NOFOLLOW);
				} else if (code === "ENOENT") {
					fs.closeSync(dir);
					return undefined;
				} else {
					throw new Refused(config.gate.messages.outside);
				}
			}
			fs.closeSync(dir);
			dir = next;
		}
		if (!insideRoot(config, located(dir, path))) throw new Refused(config.gate.messages.outside);
		return { dir, path, leaf };
	} catch (error) {
		try {
			fs.closeSync(dir);
		} catch {}
		throw error;
	}
}

/** Opens a workspace file without following any link, or `undefined` if it does not exist. */
function openFile(config: Config, absolute: string, flags: number): number | undefined {
	const parent = openParent(config, absolute, false);
	if (!parent) return undefined;
	try {
		let fd: number;
		try {
			fd = fs.openSync(at(parent.dir, parent.leaf), flags | C.O_NOFOLLOW | C.O_NONBLOCK);
		} catch (error) {
			const code = (error as NodeJS.ErrnoException).code;
			if (code === "ENOENT") return undefined;
			if (code === "ELOOP") throw new Refused(config.gate.messages.outside);
			throw error;
		}
		if (!fs.fstatSync(fd).isFile() || !insideRoot(config, located(fd, join(parent.path, parent.leaf)))) {
			fs.closeSync(fd);
			throw new Refused(config.gate.messages.outside);
		}
		return fd;
	} finally {
		fs.closeSync(parent.dir);
	}
}

function readAll(fd: number): Buffer {
	const chunks: Buffer[] = [];
	const chunk = Buffer.alloc(1 << 16);
	let position = 0;
	for (;;) {
		const n = fs.readSync(fd, chunk, 0, chunk.length, position);
		if (n === 0) return Buffer.concat(chunks);
		chunks.push(Buffer.from(chunk.subarray(0, n)));
		position += n;
	}
}

/** Digest of the open file. The same bytes `version` compares, read from this descriptor. */
function versionOf(fd: number): { exists: true; sha256: string } {
	return { exists: true, sha256: createHash("sha256").update(readAll(fd)).digest("hex") };
}

/** The version of a workspace file EVY compares at claim: whether it exists, and its digest. */
function version(config: Config, absolute: string): { exists: boolean; sha256: string | null } {
	const fd = openFile(config, absolute, C.O_RDONLY);
	if (fd === undefined) return { exists: false, sha256: null };
	try {
		return versionOf(fd);
	} finally {
		fs.closeSync(fd);
	}
}

type Seen = { exists: boolean; sha256: string | null };

type WriteSyncFn = (fd: number, buffer: Buffer, offset: number, length: number, position: number) => number;

/** Publication uses names. Check that each still refers to the file we verified. */
function unchanged(path: string, original: fs.BigIntStats): boolean {
	const current = fs.lstatSync(path, { bigint: true, throwIfNoEntry: false });
	return (
		current?.dev === original.dev &&
		current.ino === original.ino &&
		current.ctimeNs === original.ctimeNs &&
		current.size === original.size
	);
}

/** Never truncate the target. Stage in a private directory on the same filesystem. */
export function commitWorkspaceFile(
	config: Config,
	absolute: string,
	content: string,
	seen: Seen,
	writeSync: WriteSyncFn = fs.writeSync,
): void {
	const messages = config.gate.messages;
	const parent = openParent(config, absolute, !seen.exists);
	if (!parent) throw new Refused(messages.changed);
	const { dir, path, leaf } = parent;
	let staging: string | undefined;
	let temporary: string | undefined;
	try {
		staging = fs.mkdtempSync(at(dir, ".evy-w-"));
		const name = join(staging, "content");
		const fd = fs.openSync(name, C.O_WRONLY | C.O_CREAT | C.O_EXCL | C.O_NOFOLLOW, 0o600);
		temporary = name;
		try {
			if (!insideRoot(config, located(fd, join(path, basename(staging), "content")))) {
				throw new Refused(messages.outside);
			}
			const bytes = Buffer.from(content, "utf8");
			let offset = 0;
			while (offset < bytes.length) {
				const written = writeSync(fd, bytes, offset, bytes.length - offset, offset);
				if (written <= 0) throw new Error("write made no progress");
				offset += written;
			}
			fs.fsyncSync(fd);
			const staged = fs.fstatSync(fd, { bigint: true });
			if (staged.size !== BigInt(bytes.length) || staged.nlink !== 1n) throw new Refused(messages.changed);
			const target = at(dir, leaf);
			if (!seen.exists) {
				// link never replaces a file that arrived while the owner decided.
				if (!unchanged(name, staged)) throw new Refused(messages.changed);
				fs.linkSync(name, target);
				return;
			}
			// Keep the prior read/write access check. Refuse to split hard links or
			// replace a file owned by a different user or group.
			const original = fs.openSync(target, C.O_RDWR | C.O_NOFOLLOW | C.O_NONBLOCK);
			try {
				const stat = fs.fstatSync(original, { bigint: true });
				if (
					!stat.isFile() ||
					stat.nlink !== 1n ||
					stat.uid !== staged.uid ||
					stat.gid !== staged.gid ||
					!insideRoot(config, located(original, join(path, leaf)))
				) {
					throw new Refused(messages.outside);
				}
				if (!same(versionOf(original), seen) || !unchanged(name, staged)) throw new Refused(messages.changed);
				fs.fchmodSync(fd, Number(stat.mode & 0o777n));
				if (!unchanged(target, stat)) throw new Refused(messages.changed);
				fs.renameSync(name, target);
				temporary = undefined;
			} finally {
				fs.closeSync(original);
			}
		} finally {
			fs.closeSync(fd);
		}
	} catch (error) {
		const code = (error as NodeJS.ErrnoException).code;
		if (code === "ENOENT" || code === "EEXIST") throw new Refused(messages.changed);
		if (code === "ELOOP" || code === "ENOTDIR" || code === "EISDIR") throw new Refused(messages.outside);
		throw error;
	} finally {
		try {
			if (temporary) fs.rmSync(temporary, { force: true });
			if (staging) fs.rmdirSync(staging);
		} finally {
			fs.closeSync(dir);
		}
	}
}

/** A command's environment: Pi's, without Pi's own variables, with the owner's `HOME` and `PATH`
 * and this launch's mark. */
export function commandEnvironment(config: Config, base: NodeJS.ProcessEnv): NodeJS.ProcessEnv {
	const c = config.commands;
	const env: NodeJS.ProcessEnv = {};
	for (const [name, value] of Object.entries(base)) {
		if (c.unset.includes(name) || c.unset_prefixes.some((prefix) => name.startsWith(prefix))) continue;
		env[name] = value;
	}
	return { ...env, ...c.set, ...(c.mark ? { [c.mark.variable]: c.mark.value } : {}) };
}

/** The shell text that runs `command` holding this launch's mark file open. */
function markedCommand(config: Config, command: string): string {
	return (config.commands.mark?.prefix ?? "") + command;
}

// ---------------------------------------------------------------------------------------------
// The gate
// ---------------------------------------------------------------------------------------------

export default function (pi: ExtensionAPI) {
	let config: Config;
	try {
		config = loadConfig();
	} catch (error) {
		// No usable gate: activate nothing. Pi keeps `defaultTools: []`, so no native tool runs.
		console.error(`EVY's gate keeps native tools off: ${(error as Error).message}`);
		return;
	}
	const keys = config.gate.argument_keys;
	const messages = config.gate.messages;
	const enabled = new Set(config.tools);
	const blocked = new Set(config.blocked);
	const prepared = new Map<string, Prepared>();

	/** The arguments EVY decides on. `path` is already resolved. A change carries the file's
	 * version, read again on every call, and `overrides` are what a write is about to use. */
	function argumentsFor(
		tool: string,
		input: Record<string, unknown>,
		path: string,
		overrides: Record<string, unknown> = {},
	): Record<string, unknown> {
		const args: Record<string, unknown> = { ...input, ...overrides, [keys.path]: path };
		if (tool !== "read") args[keys.target] = version(config, path);
		return args;
	}

	/** The call's own arguments, with its path resolved against `cwd`. A command's are its own. */
	function decided(tool: string, input: Record<string, unknown>, cwd: string): Record<string, unknown> {
		if (tool === "bash") return { ...input };
		const raw = input[keys.path];
		if (typeof raw !== "string") throw new Refused(messages.outside);
		const path = resolveLike(raw, cwd);
		components(config, path);
		return argumentsFor(tool, input, path);
	}

	async function claim(
		id: string,
		tool: string,
		args: Record<string, unknown>,
		signal?: AbortSignal,
	): Promise<Prepared> {
		const entry = prepared.get(id);
		prepared.delete(id);
		if (!entry || entry.tool !== tool) throw new Refused(messages.different);
		if (!same(entry.arguments, args)) {
			throw new Refused(
				same({ ...entry.arguments, [keys.target]: null }, { ...args, [keys.target]: null })
					? messages.changed
					: messages.different,
			);
		}
		let answer: Record<string, unknown>;
		try {
			answer = await ask(
				config,
				config.protocol.verbs.claim,
				{ operation: entry.operation, permit: entry.permit, arguments: args },
				config.timeouts_ms.call,
				signal,
			);
		} catch {
			throw new Refused(messages.unavailable);
		}
		if (answer[config.gate.claimed_field] !== true) {
			throw new Refused(refusal(config, answer[config.gate.reason_field]));
		}
		return entry;
	}

	/** Reports the outcome; EVY records it even when the turn has ended. Never throws. */
	async function complete(entry: Prepared, outcome: string, reply?: string): Promise<void> {
		const fields: Record<string, unknown> = { operation: entry.operation, outcome };
		if (reply !== undefined) fields.reply = reply;
		try {
			await ask(config, config.protocol.verbs.complete, fields, config.timeouts_ms.call);
		} catch {}
	}

	/** Runs `effect` once EVY confirmed the claim, and reports what happened. */
	async function claimed<T>(
		id: string,
		tool: string,
		args: Record<string, unknown>,
		effect: () => T | Promise<T>,
		signal?: AbortSignal,
	): Promise<T> {
		const entry = await claim(id, tool, args, signal);
		const o = config.protocol.outcomes;
		let result: T;
		try {
			result = await effect();
		} catch (error) {
			// Failed, stopped or timed out: it may still have done something.
			await complete(entry, o.unknown);
			throw error;
		}
		await complete(entry, o.completed);
		return result;
	}

	/** Pi's operations for one call, confined to the workspace and claimed at their effect. */
	function operations(id: string, tool: string, input: Record<string, unknown>) {
		const args = (path: string, overrides: Record<string, unknown> = {}) => argumentsFor(tool, input, path, overrides);
		const openExisting = (path: string) => {
			const fd = openFile(config, path, C.O_RDONLY);
			if (fd === undefined) throw Object.assign(new Error(`ENOENT: ${path}`), { code: "ENOENT" });
			return fd;
		};
		const access = async (path: string) => {
			fs.closeSync(openExisting(path));
		};
		const readExisting = (path: string) => {
			const fd = openExisting(path);
			try {
				return readAll(fd);
			} finally {
				fs.closeSync(fd);
			}
		};
		const commit = (path: string, content: string, overrides: Record<string, unknown> = {}) => {
			const call = args(path, overrides);
			return claimed(id, tool, call, () => commitWorkspaceFile(config, path, content, call[keys.target] as Seen));
		};
		switch (tool) {
			case "read":
				return {
					access,
					readFile: (path: string) => claimed(id, tool, args(path), () => readExisting(path)),
				};
			case "write":
				return {
					// Directories are made with the file, after the claim.
					mkdir: async (_dir: string) => {},
					writeFile: (path: string, content: string) => commit(path, content, { content }),
				};
			case "edit":
				return {
					access,
					// Reading the file to edit is part of the checked operation: it must still be
					// the version EVY saw, and the operation prepared for this tool.
					readFile: async (path: string) => {
						const entry = prepared.get(id);
						if (!entry || entry.tool !== tool) throw new Refused(messages.different);
						if (!same(entry.arguments[keys.target], version(config, path))) {
							throw new Refused(messages.changed);
						}
						return readExisting(path);
					},
					writeFile: (path: string, content: string) => commit(path, content),
				};
			default:
				throw new Refused(messages.not_enabled);
		}
	}

	/** Pi's command runner for one call: it claims the command it is about to start, exactly as
	 * EVY checked it, starts it with this launch's mark, and reports how it ended. */
	function shell(id: string, input: Record<string, unknown>): BashOperations {
		const local = createLocalBashOperations();
		return {
			exec: (command, cwd, options) =>
				claimed(
					id,
					"bash",
					{ ...input, [keys.command]: command },
					() => local.exec(markedCommand(config, command), cwd, options),
					options.signal,
				),
		};
	}

	/** Every command starts in the workspace, as the owner. */
	const spawnHook = (context: { command: string; cwd: string; env: NodeJS.ProcessEnv }) => ({
		command: context.command,
		cwd: config.workspace,
		env: commandEnvironment(config, context.env),
	});

	const bash = (cwd: string, options?: { operations?: BashOperations }) =>
		createBashToolDefinition(cwd, { operations: options?.operations, spawnHook, exposeSessionEnvironment: false });

	const definitions = {
		read: createReadToolDefinition,
		write: createWriteToolDefinition,
		edit: createEditToolDefinition,
		bash,
	} as const;

	for (const tool of config.tools) {
		const create = definitions[tool as keyof typeof definitions];
		if (!create) continue;
		const base = create(config.workspace);
		pi.registerTool({
			...base,
			defaultActive: false,
			async execute(
				id: string,
				params: unknown,
				signal: AbortSignal | undefined,
				onUpdate: AgentToolUpdateCallback | undefined,
				ctx: ExtensionToolContext,
			) {
				const input = params as Record<string, unknown>;
				const ops = (tool === "bash" ? shell(id, input) : operations(id, tool, input)) as never;
				const own = create(config.workspace, { operations: ops });
				try {
					return await own.execute(id, params as never, signal, onUpdate as never, ctx);
				} finally {
					prepared.delete(id);
				}
			},
		} as never);
	}

	const browser = config.browser;
	const browserTools = new Set(browser?.tools ?? []);
	/** Browser calls EVY let through and claimed, until their result is reported. */
	const browsing = new Map<string, Prepared>();
	const isBrowserTool = (tool: string) => browser !== undefined && tool.startsWith(browser.server.tools_prefix);

	/** Asks EVY whether call `id` of `tool` may run with `args` in `cwd`, and keeps its permit.
	 * Returns the block, with why, unless it may. */
	async function prepare(
		id: string,
		tool: string,
		args: Record<string, unknown>,
		cwd: string,
		ctx: { signal?: AbortSignal; sessionManager: { getSessionId(): string } },
	): Promise<{ block: true; reason: string } | undefined> {
		let answer: Record<string, unknown>;
		try {
			answer = await ask(
				config,
				config.protocol.verbs.prepare,
				{ session_id: ctx.sessionManager.getSessionId(), tool_call_id: id, tool, arguments: args, cwd },
				config.timeouts_ms.prepare,
				ctx.signal,
			);
		} catch {
			return { block: true, reason: messages.unavailable };
		}
		const g = config.gate;
		const operation = answer[g.operation_field];
		const permit = answer[g.permit_field];
		if (answer[g.decision_field] !== g.proceed || typeof operation !== "string" || typeof permit !== "string") {
			return { block: true, reason: refusal(config, answer[g.reason_field]) };
		}
		prepared.set(id, { tool, arguments: args, operation, permit });
		return undefined;
	}

	/** Asks EVY before a browser tool runs, and claims the call's own arguments. Returns the block,
	 * with why, unless it may. */
	async function gateBrowser(
		tool: string,
		id: string,
		input: Record<string, unknown>,
		ctx: { cwd: string; signal?: AbortSignal; sessionManager: { getSessionId(): string } },
	): Promise<{ block: true; reason: string } | undefined> {
		if (!browserTools.has(tool)) return { block: true, reason: messages.not_enabled };
		const refused = await prepare(id, tool, { ...input }, ctx.cwd, ctx);
		if (refused) return refused;
		try {
			browsing.set(id, await claim(id, tool, { ...input }, ctx.signal));
		} catch (error) {
			return { block: true, reason: error instanceof Refused ? error.message : messages.unavailable };
		}
		return undefined;
	}

	pi.on("tool_result", async (event) => {
		const entry = browsing.get(event.toolCallId);
		if (!browser || !entry) return undefined;
		browsing.delete(event.toolCallId);
		const text = event.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n");
		const o = config.protocol.outcomes;
		const reply = browser.reply_tools.includes(entry.tool) ? text.slice(0, browser.reply_chars) : undefined;
		// An error may still have done something in the page.
		await complete(entry, event.isError ? o.unknown : o.completed, reply);
		if (!browser.server.unreachable.some((marker) => text.includes(marker))) return undefined;
		return { content: [...event.content, { type: "text" as const, text: browser.server.first_step }] };
	});

	pi.on("tool_call", async (event, ctx) => {
		const tool = event.toolName;
		if (isBrowserTool(tool)) {
			return await gateBrowser(tool, event.toolCallId, event.input as Record<string, unknown>, ctx);
		}
		if (!enabled.has(tool) || !(tool in definitions)) {
			return blocked.has(tool) || enabled.has(tool) ? { block: true, reason: messages.not_enabled } : undefined;
		}
		const input = event.input as Record<string, unknown>;
		// A command starts in the workspace whatever the session's folder.
		const cwd = tool === "bash" ? config.workspace : ctx.cwd;
		let args: Record<string, unknown>;
		try {
			args = decided(tool, input, cwd);
		} catch (error) {
			return { block: true, reason: error instanceof Refused ? error.message : messages.outside };
		}
		return await prepare(event.toolCallId, tool, args, cwd, ctx);
	});

	pi.on("session_start", async () => {
		// The hook above is in place: only now may the enabled tools appear, beside whatever is
		// already active (EVY's MCP tools).
		const active = pi.getActiveTools().filter((name) => !blocked.has(name) || enabled.has(name));
		const gated = config.tools.filter((tool) => tool in definitions);
		pi.setActiveTools([...new Set([...active, ...gated])]);
	});

	// The hooks above are in place: only now may the browser's server exist. Pi starts it on
	// `session_start` and declares its tools directly.
	if (browser) {
		const { name, command, args, env } = browser.server;
		try {
			pi.registerMcpServer(name, { command, args, env, exposure: "direct" } as never);
		} catch (error) {
			console.error(`EVY's gate keeps the browser tools off: ${(error as Error).message}`);
		}
	}
}
