# Finds where code loads the files of config/fixtures, for scripts/lib/fixture-readers.sh. It runs
# after scripts/lib/source-lines.awk and prints `fixture\034source file\034line\034kind`. The kinds:
#   include      include_str! or include_bytes!
#   read         a read of the path in the same statement: fs::read*, File::open, open, readFile*, import
#   name         the path is bound to a name that later code of the file uses, or that others can import
#   environment  the file is named beside a variable a script sets to a folder of fixtures
#   path         any other string that is a path and nothing else, such as the argument of a helper
# None of these: a comment, a path inside a sentence, the argument of a message, and a path bound to
# a name nothing uses. A path in parts, as in `root / "config" / "fixtures" / "a.json"` or
# `root.join("config/fixtures").join("a.json")`, counts as one.
#
# It must run on macOS awk, mawk and gawk, as source-lines.awk does.

BEGIN {
    FIXTURE = "config/fixtures/[A-Za-z0-9_./-]+"
    READER = "fs::read|File::open|(^|[^A-Za-z0-9_])open\\(|read_text\\(|read_bytes\\(|readFile|(^|[^A-Za-z0-9_])(import|require|from)[ (]"
    MESSAGE = "((panic|print|println|eprint|eprintln|unreachable|todo|debug|info|warn|error)!|(^|[^A-Za-z0-9_])(expect|context|print|fail)|console\\.[a-z]+)\\([^()]*$"
}

FNR == 1 {
    end_file()
    source = path
    size = depth = base = open = parts = names = 0
}

{
    size = FNR
    codes[FNR] = code
    text = raw
    if (comment != "") text = (kind == "plain" && index(raw, comment)) ? substr(raw, 1, index(raw, comment) - 1) : code
}

lang == "sh" { shell_line(); next }

# A statement goes on while a bracket is open, after `=`, and where the next line starts with `.`.
# A line that ends in a brace or a semicolon ends it, so a test's body is not one statement.
{
    if (parts && !open && text !~ /^[ \t]*[.\/]/) end_statement()
    if (text !~ /^[ \t]*$/) { parts++; part[parts] = text; part_line[parts] = FNR }
    brackets = code
    depth += gsub(/[(\[]/, "", brackets)
    depth -= gsub(/[)\]]/, "", brackets)
    if (depth < base) base = depth
    open = depth > base || code ~ /=[ \t]*$/
    if (code ~ /[;{}][ \t]*$/) { end_statement(); base = depth; open = 0 }
}

END { end_file() }

function found(fixture, line, how) { print fixture SEP source SEP line SEP how }

# A script passes a path as a word, or sets a variable to the folder of the fixtures.
function shell_line(    rest, name) {
    if (text ~ /^[ \t]*(echo|printf|fail) /) return
    if (match(text, /[A-Z_]+="?[^" ]*config\/fixtures[^" ]*/)) {
        rest = substr(text, RSTART, RLENGTH)
        name = rest; sub(/=.*/, "", name)
        sub(/^.*config\/fixtures/, "config/fixtures", rest); sub(/\/$/, "", rest)
        folder[name] = rest
    }
    rest = text
    while (match(rest, FIXTURE)) {
        found(substr(rest, RSTART, RLENGTH), FNR, "path")
        rest = substr(rest, RSTART + RLENGTH)
    }
}

function end_statement(    i, all, before, literal, rest, how, name) {
    for (i = 1; i <= parts; i++) all = all (i == 1 ? "" : " ") part[i]
    if (all ~ /fixtures|FIXTURES/) {
        in_folder(all)
        # Joined parts become one path. A part with a dot is the file, so what follows it is not joined.
        gsub(/["'][ ]*\/[ ]*["']/, "/", all)
        gsub(/["'][ ]*\)[ ]*\.join\([ ]*["']/, "/", all)
        while (match(all, /["'], *["']fixtures/)) all = substr(all, 1, RSTART - 1) "/" substr(all, RSTART + RLENGTH - 8)
        while (match(all, /fixtures[A-Za-z0-9_\/-]*["'], *["']/)) {
            rest = substr(all, RSTART, RLENGTH); sub(/["'], *["']$/, "/", rest)
            all = substr(all, 1, RSTART - 1) rest substr(all, RSTART + RLENGTH)
        }
        rest = all; before = ""
        while (match(rest, "[\"'`][^\"'` ]*" FIXTURE "[\"'`]")) {
            literal = substr(rest, RSTART + 1, RLENGTH - 2)
            sub(/^.*config\/fixtures/, "config/fixtures", literal)
            before = before substr(rest, 1, RSTART - 1)
            rest = substr(rest, RSTART + RLENGTH)
            if (before ~ /include_(str|bytes)!\([ ]*$/) how = "include"
            else if (before ~ MESSAGE) how = ""
            else if (all ~ READER) how = "read"
            else {
                how = "path"
                name = bound_name(all)
                if (name != "") { bind(name, literal); how = "" }
            }
            if (how != "") found(literal, line_of(literal), how)
        }
    }
    parts = 0
}

# The line of the statement that has the last part of the path.
function line_of(fixture,    i) {
    sub(/^.*\//, "", fixture)
    for (i = 1; i <= parts; i++) if (index(part[i], fixture)) return part_line[i]
    return part_line[1]
}

# `VARIABLE ... "a.json"`, where a script sets the variable to a folder of fixtures.
function in_folder(all,    name, rest, file) {
    for (name in folder) {
        if (!index(all, name) || !match(all, /["'][A-Za-z0-9_.\/-]+\.[a-z]+["']/)) continue
        file = substr(all, RSTART + 1, RLENGTH - 2)
        found(folder[name] "/" file, line_of(file), "environment")
    }
}

# The name a statement binds its value to, or "".
function bound_name(all) {
    sub(/^[ \t]+/, "", all)
    is_shared = sub(/^(pub(\([a-z ]+\))?|export) /, "", all)
    if (all !~ /^((const|static|let|var) )?(mut )?[A-Za-z_][A-Za-z0-9_]*(: *[^=]*)? *=[^=>]/) return ""
    sub(/^(const|static|let|var) /, "", all)
    sub(/^mut /, "", all)
    sub(/[^A-Za-z0-9_].*$/, "", all)
    return all
}

function bind(name, fixture) {
    names++
    name_of[names] = name; bound[names] = fixture; shared[names] = is_shared
    bound_line[names] = line_of(fixture); bound_from[names] = part_line[1]; bound_to[names] = part_line[parts]
}

function end_file(    i, k) {
    if (parts) end_statement()
    for (i = 1; i <= names; i++) {
        for (k = 1; k <= size && !shared[i]; k++)
            if ((k < bound_from[i] || k > bound_to[i]) && (" " codes[k] " ") ~ ("[^A-Za-z0-9_]" name_of[i] "[^A-Za-z0-9_]")) break
        if (shared[i] || k <= size) found(bound[i], bound_line[i], "name")
    }
    names = 0
}
