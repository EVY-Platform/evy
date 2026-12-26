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
	// The account lists its deleted notes too, in a folder that has its name in the owner's language.
	const deleted = () => {
		const app = $.NSBundle.bundleWithPath(
			"/System/Library/PrivateFrameworks/NotesShared.framework",
		);
		const key = "Recently Deleted";
		const name = ObjC.unwrap(app.localizedStringForKeyValueTable(key, key, $()));
		const folders = account.folders.whose({ name })();
		return new Set(folders.flatMap((folder) => folder.notes.id()));
	};
	const one = () => {
		const matching = account.notes.whose({ id: request.id })();
		return matching.length === 1 && !deleted().has(request.id) ? matching[0] : null;
	};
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
		// Every word has to be in the note, in any order. The app ignores case.
		const has = request.words.map((word) => ({
			_or: [{ name: { _contains: word } }, { plaintext: { _contains: word } }],
		}));
		const found = has.reduce((notes, test) => notes.whose(test), account.notes);
		const gone = deleted();
		const dates = found.modificationDate();
		const kept = found
			.id()
			.map((id, at) => ({ id, modified: dates[at] }))
			.filter((note) => !gone.has(note.id))
			.sort((a, b) => b.modified - a.modified);
		const list = kept.slice(0, request.max).map(({ id, modified }) => ({
			id,
			title: account.notes.byId(id).name(),
			modified: modified.toISOString(),
		}));
		return JSON.stringify({ notes: list, more: kept.length > list.length });
	}
	if (request.action === "read") {
		const note = one();
		if (!note) return failed("no_note");
		if (note.passwordProtected()) return failed("locked");
		return JSON.stringify({
			id: note.id(),
			title: note.name(),
			modified: note.modificationDate().toISOString(),
			text: note.plaintext(),
			attachments: note.attachments.length,
		});
	}
	if (request.action === "create") {
		const note = notes.Note({
			body: `<div><h1>${escaped(request.title)}</h1></div>${lines(request.body)}`,
		});
		account.defaultFolder().notes.push(note);
		return JSON.stringify({ id: note.id(), title: note.name() });
	}
	if (request.action === "append") {
		const note = one();
		if (!note) return failed("no_note");
		if (note.passwordProtected()) return failed("locked");
		// Writing a body through the app drops what is attached to the note.
		if (note.attachments.length > 0) return failed("attachments");
		note.body = note.body() + lines(request.text);
		return JSON.stringify({ id: note.id(), title: note.name() });
	}
	return failed("no_action");
}
