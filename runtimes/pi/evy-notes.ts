// The Notes app of a Mac, as tools of Pi. The host writes this extension beside its script (notes.js)
// and its contract (config/contracts/notes.json), and names it in Pi's settings on a Mac alone. Each
// call passes EVY's hook (evy-hook.ts) first, as every tool of Pi does.
import { execFile } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import type { ExtensionAPI, ToolDefinition } from "@earendil-works/pi-coding-agent";

type Contract = {
	program: string;
	arguments: string[];
	not_allowed: string;
	limits: { wait_s: number; found: number; text_characters: number; result_bytes: number };
	tools: Record<string, { description: string; changes: boolean; input_schema: ToolDefinition["parameters"] }>;
	errors: Record<string, string> & { not_allowed: string; failed: string; late: string; unsure: string };
};

const beside = (name: string) => fileURLToPath(new URL(name, import.meta.url));

/** The script's answer to `request`. Rejects with the text of an error, for the model. */
function ask(notes: Contract, changes: boolean, request: string, signal?: AbortSignal): Promise<string> {
	const { limits, errors } = notes;
	return new Promise((resolve, reject) => {
		const child = execFile(
			notes.program,
			[...notes.arguments, beside("notes.js")],
			{ timeout: limits.wait_s * 1000, maxBuffer: limits.result_bytes, killSignal: "SIGKILL", signal },
			(error, stdout, stderr) => {
				const fail = (text: string) => reject(new Error(text));
				if (error) {
					if (stderr.includes(notes.not_allowed)) return fail(errors.not_allowed);
					// Without a process id it never started.
					if (child.pid === undefined) return fail(errors.failed);
					// What did not say how it ended may have written the note. The hook reads that from this text.
					if (changes) return fail(errors.unsure);
					return fail(error.killed && error.code === null ? errors.late : errors.failed);
				}
				let answer: { error?: string };
				try {
					answer = JSON.parse(stdout);
				} catch {
					return fail(changes ? errors.unsure : errors.failed);
				}
				if (answer.error !== undefined) return fail(errors[answer.error] ?? errors.failed);
				resolve(stdout.trim());
			},
		);
		// A child that ended without reading its input: the callback above says how it ended.
		child.stdin?.on("error", () => {});
		child.stdin?.end(request);
	});
}

export default function (pi: ExtensionAPI) {
	const notes: Contract = JSON.parse(readFileSync(beside("notes.json"), "utf8"));
	for (const [name, tool] of Object.entries(notes.tools)) {
		pi.registerTool({
			name,
			label: name,
			description: tool.description,
			parameters: tool.input_schema,
			// Two that extend one note at once would lose what the first added.
			executionMode: "sequential",
			async execute(_id, given, signal) {
				const request = JSON.stringify({ tool: name, arguments: given, limits: notes.limits });
				const text = await ask(notes, tool.changes, request, signal);
				return { content: [{ type: "text", text }], details: undefined };
			},
		});
	}
}
