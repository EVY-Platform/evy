// What EVY does in Apple's Notes app, run by osascript as JavaScript. The request is JSON on standard
// input: nothing the owner or a model wrote is part of the script or shows in the list of processes.
// The answer is JSON: the result, or the word of an error in config/contracts/notes.json.
ObjC.import("Foundation");

function run() {
	const input = $.NSFileHandle.fileHandleWithStandardInput.readDataToEndOfFile;
	const json = $.NSString.alloc.initWithDataEncoding(input, $.NSUTF8StringEncoding);
	const { tool, arguments: given, limits } = JSON.parse(ObjC.unwrap(json));
	const app = Application("Notes");
	const failed = (error) => JSON.stringify({ error });
	const has = (...names) => names.every((name) => typeof given[name] === "string");

	// Each account lists its deleted notes too, in a folder that has its name in the owner's language.
	const deleted = () => {
		const shared = $.NSBundle.bundleWithPath("/System/Library/PrivateFrameworks/NotesShared.framework");
		const key = "Recently Deleted";
		const name = ObjC.unwrap(shared.localizedStringForKeyValueTable(key, key, $()));
		const folders = app.accounts().flatMap((account) => account.folders.whose({ name })());
		return new Set(folders.flatMap((folder) => folder.notes.id()));
	};
	const one = () => {
		const matching = app.notes.whose({ id: given.id })();
		return matching.length === 1 && !deleted().has(given.id) ? matching[0] : null;
	};
	// People see a note that is shared itself, or is in a folder that is, however far up. An account,
	// where the folders end, has no such property.
	const shared = (note) => {
		if (note.shared()) return true;
		const accounts = app.accounts.id();
		for (let at = note.container(); !accounts.includes(at.id()); at = at.container()) {
			if (at.shared()) return true;
		}
		return false;
	};
	const escaped = (text) => text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
	const lines = (text) =>
		text
			.split(/\r?\n/)
			.map((line) => `<div>${escaped(line) || "<br>"}</div>`)
			.join("");

	if (tool === "notes_search") {
		// Every word has to be in the note, in any order. The app ignores case.
		const words = (given.query ?? "").split(/\s+/).filter((word) => word !== "");
		const found = words.reduce(
			(notes, word) => notes.whose({ _or: [{ name: { _contains: word } }, { plaintext: { _contains: word } }] }),
			app.notes,
		);
		const gone = deleted();
		const dates = found.modificationDate();
		const kept = found
			.id()
			.map((id, at) => ({ id, modified: dates[at] }))
			.filter((note) => !gone.has(note.id))
			.sort((a, b) => b.modified - a.modified);
		const notes = kept.slice(0, limits.found).map(({ id, modified }) => ({
			id,
			title: app.notes.byId(id).name(),
			modified: modified.toISOString(),
		}));
		return JSON.stringify({ notes, more: kept.length > notes.length });
	}
	if (tool === "notes_read") {
		if (!has("id")) return failed("arguments");
		const note = one();
		if (!note) return failed("no_note");
		if (note.passwordProtected()) return failed("locked");
		const text = note.plaintext();
		return JSON.stringify({
			title: note.name(),
			modified: note.modificationDate().toISOString(),
			text: text.slice(0, limits.text_characters),
			text_is_whole: text.length <= limits.text_characters,
			attachments: note.attachments.length,
		});
	}
	if (tool === "notes_create") {
		if (!has("title", "text")) return failed("arguments");
		const note = app.Note({ body: `<div><h1>${escaped(given.title)}</h1></div>${lines(given.text)}` });
		app.defaultAccount().defaultFolder().notes.push(note);
		return JSON.stringify({ created: { id: note.id(), title: note.name() } });
	}
	if (tool === "notes_append") {
		if (!has("id", "text")) return failed("arguments");
		const note = one();
		if (!note) return failed("no_note");
		if (note.passwordProtected()) return failed("locked");
		// Writing a body through the app drops what is attached to the note.
		if (note.attachments.length > 0) return failed("attachments");
		if (shared(note)) return failed("shared");
		note.body = note.body() + lines(given.text);
		return JSON.stringify({ changed: { id: note.id(), title: note.name() } });
	}
	return failed("failed");
}
