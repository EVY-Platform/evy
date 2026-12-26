// What EVY does in Apple's Notes app, run by osascript as JavaScript. The request is JSON on standard
// input: nothing the owner or a model wrote is part of the script or shows in the list of processes.
// The answer is JSON.
ObjC.import("Foundation");

function run() {
	const input = $.NSFileHandle.fileHandleWithStandardInput.readDataToEndOfFile;
	const text = $.NSString.alloc.initWithDataEncoding(input, $.NSUTF8StringEncoding);
	const request = JSON.parse(ObjC.unwrap(text));
	const notes = Application("Notes");
	const failed = (error) => JSON.stringify({ error });
	if (request.action === "accounts") {
		return JSON.stringify({ accounts: notes.accounts.name() });
	}
	const named = notes.accounts.whose({ name: request.account })();
	if (named.length !== 1) return failed("no_account");
	const account = named[0];
	const escaped = (text) =>
		text
			.replace(/&/g, "&amp;")
			.replace(/</g, "&lt;")
			.replace(/>/g, "&gt;");
	const lines = (text) =>
		text
			.split("\n")
			.map((line) => `<div>${escaped(line) || "<br>"}</div>`)
			.join("");
	if (request.action === "find") {
		const found = account.notes.whose({ name: { _contains: request.title } });
		const some = Math.min(found.length, request.max);
		const list = [];
		for (let at = 0; at < some; at++) {
			const note = found[at];
			list.push({
				id: note.id(),
				title: note.name(),
				modified: note.modificationDate().toISOString(),
			});
		}
		return JSON.stringify({ notes: list, more: found.length > some });
	}
	if (request.action === "create") {
		const note = notes.Note({
			body: `<div><h1>${escaped(request.title)}</h1></div>${lines(request.body)}`,
		});
		account.defaultFolder().notes.push(note);
		return JSON.stringify({ id: note.id(), title: note.name() });
	}
	if (request.action === "append") {
		const matching = account.notes.whose({ id: request.id })();
		if (matching.length !== 1) return failed("no_note");
		const note = matching[0];
		if (note.passwordProtected()) return failed("locked");
		// Writing a body through the app drops what is attached to the note.
		if (note.attachments.length > 0) return failed("attachments");
		note.body = note.body() + lines(request.text);
		return JSON.stringify({ id: note.id(), title: note.name() });
	}
	return failed("no_action");
}
