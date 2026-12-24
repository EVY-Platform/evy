# Splits source files into lines of code and comment, for the rules in scripts/lib/rules.awk, which
# runs after it on each line. It sets:
#   path          the file
#   kind          "plain", "doc" (Rust `///` and `//!`, Python docstrings) or empty
#   comment, code the line's comment text, and its code with the strings emptied
#   raw           the line
#   is_new        whether the line changed
# -v changed=<file> lists the changed lines as `path\034line`, or `path\034*` for a whole file.
# Both files must run on macOS awk and on mawk: no regex intervals, no \b, no gensub.

BEGIN {
    SEP = "\034"
    while ((getline entry < changed) > 0) is_changed[entry] = 1
}

FNR == 1 {
    path = FILENAME
    sub(/^\.\//, "", path)
    lang = language(path)
    state = ""
}

{
    raw = $0
    sub(/\r$/, "", raw)
    comment = ""
    code = ""
    kind = ""
    if (lang == "text") code = raw
    else if (state == "heredoc") {
        word = raw
        sub(/^[ \t]+/, "", word)
        if (word == closing) state = ""
    } else split_line(raw)
    if (state == "line-string") state = ""
    if (lang == "sh" && state == "" && code ~ /<</) open_heredoc(raw)
    is_new = ((path SEP FNR) in is_changed) || ((path SEP "*") in is_changed)
}

function language(name) {
    if (name ~ /\.rs$/) return "rs"
    if (name ~ /\.(ts|mjs|js|css)$/) return "js"
    if (name ~ /\.py$/) return "py"
    if (name ~ /\.sh$/) return "sh"
    if (name ~ /\.sql$/) return "sql"
    if (name ~ /\.(toml|yml|yaml|env|in|awk)$/ || name ~ /(^|\/)\.(gitignore|env\.example)$/) return "conf"
    return "text"
}

function open_heredoc(text) {
    if (!match(text, /<<-?[ ]*\\?["']?[A-Za-z_][A-Za-z_0-9]*/)) return
    if (substr(text, RSTART + 2, 1) == "<" || (RSTART > 1 && substr(text, RSTART - 1, 1) == "<")) return
    closing = substr(text, RSTART, RLENGTH)
    gsub(/[^A-Za-z_0-9]/, "", closing)
    state = "heredoc"
}

# Reads up to the end of the open string or block comment; returns what is left of the line.
function close_open(rest,    at, pattern) {
    if (state == "string" || state == "line-string") {
        if (quote == "\"") pattern = "^([^\"\\\\]|\\\\.)*\""
        else if (quote == "`") pattern = "^([^`\\\\]|\\\\.)*`"
        else if (lang == "sh" || lang == "sql") pattern = "^[^']*'"
        else pattern = "^([^'\\\\]|\\\\.)*'"
        if (!match(rest, pattern)) return ""
        state = ""
        return substr(rest, RLENGTH + 1)
    }
    at = index(rest, closing)
    if (state != "raw") comment = comment (at ? substr(rest, 1, at - 1) : rest)
    if (state == "docstring") kind = "doc"
    if (state == "block") kind = block_kind
    if (!at) return ""
    state = ""
    return substr(rest, at + length(closing))
}

function split_line(rest,    token, before, after, tokens) {
    if (lang == "rs" || lang == "js") tokens = "//|/[*]|[\"'`]"
    else if (lang == "sql") tokens = "--|/[*]|[\"']"
    else if (lang == "sh") tokens = "\\\\|#|[\"']"
    else tokens = "#|[\"']"
    while (rest != "") {
        if (state != "") {
            rest = close_open(rest)
            continue
        }
        if (!match(rest, tokens)) {
            code = code rest
            return
        }
        token = substr(rest, RSTART, RLENGTH)
        before = code substr(rest, 1, RSTART - 1)
        after = substr(rest, RSTART + RLENGTH)
        if (token == "\\") {
            code = before "\\" substr(after, 1, 1)
            rest = substr(after, 2)
        } else if (token == "#" && lang != "py" && before != "" && before !~ /[ \t;(]$/) {
            code = before "#"
            rest = after
        } else if (token == "//" || token == "--" || token == "#") {
            code = before
            comment = comment token after
            kind = "plain"
            if (lang == "rs" && after ~ /^(!|\/([^\/]|$))/) kind = "doc"
            return
        } else if (token == "/*") {
            code = before
            state = "block"
            closing = "*/"
            block_kind = (after ~ /^[*!]/) ? "doc" : "plain"
            kind = block_kind
            rest = after
        } else {
            code = before token
            rest = open_string(token, before, after)
        }
    }
}

function open_string(token, before, after,    marks) {
    quote = token
    state = "string"
    if (lang == "rs") {
        if (token == "`") state = ""
        if (token == "'") {
            state = ""
            if (match(after, /^([^'\\]|\\u[{][^}]*[}]|\\x..|\\.)'/)) return substr(after, RLENGTH + 1)
        }
        if (token == "\"" && match(before, /(^|[^A-Za-z0-9_])[bc]?r#*$/)) {
            marks = substr(before, RSTART)
            gsub(/[^#]/, "", marks)
            state = "raw"
            closing = "\"" marks
        }
    } else if (lang == "py") {
        state = "line-string"
        if (substr(after, 1, 2) == token token) {
            state = (before ~ /^[ \t]*$/) ? "docstring" : "raw"
            closing = token token token
            return substr(after, 3)
        }
    } else if (lang == "js" && token != "`") {
        state = "line-string"
    } else if (lang == "conf") {
        # An apostrophe inside a word, or a quote that nothing closes, is plain text.
        state = (before ~ /[A-Za-z0-9]$/ || !index(after, token)) ? "" : "line-string"
    }
    return after
}
