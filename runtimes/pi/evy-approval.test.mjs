// Run with node --test beside evy-approval.ts and a node_modules link to the installed Pi's packages
// (live_approvals' pi_publishes_only_complete_writes does this).
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import * as fs from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { commitWorkspaceFile } from "./evy-approval.ts";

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
