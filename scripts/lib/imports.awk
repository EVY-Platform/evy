# Reads the paths Rust code imports: those of a `use`, over any number of lines and braces, and
# those the code names (`crate::a::b()`). It runs after scripts/lib/source-lines.awk.
#
# The program that uses it calls read_tokens() on each line, and has two functions:
#   read_token(t)              gets each token, and passes on to import_token(t) those it does not skip
#   import(name, alias, line)  gets each path. In a `use`, in_use is not 0 and use_number tells one
#                              `use` from the next; `alias` is the name after `as`, or empty
# before and before_that are the two tokens before t. A program that sets skip_file ends the line.

FNR == 1 {
    in_use = renaming = 0
    word = renamed = before = before_that = ""
}

function read_tokens(    rest, token) {
    rest = code
    while (!skip_file && match(rest, /[A-Za-z_][A-Za-z0-9_]*|::|[^ \t]/)) {
        token = substr(rest, RSTART, RLENGTH)
        rest = substr(rest, RSTART + RLENGTH)
        read_token(token)
        before_that = before
        before = token
    }
}

function import_token(t) {
    if (in_use) use_token(t)
    else path_token(t)
}

function use_token(t) {
    if (t == "<" && before == "use") { in_use = 0; return }
    if (t == ";") { end_use(); in_use = 0 }
    else if (t == ",") end_use()
    else if (t == "{") { prefix[in_use + 1] = prefix[in_use] word; in_use++; word = "" }
    else if (t == "}") { end_use(); in_use-- }
    else if (t == "as") renaming = 1
    else if (renaming) { renamed = t; renaming = 0 }
    else if (t != "::" || word != "") { if (word == "") word_line = FNR; word = word t }
}

function end_use() {
    if (word != "") found_path(prefix[in_use] word, renamed, word_line)
    word = renamed = ""
}

function path_token(t,    is_name) {
    is_name = t ~ /^[A-Za-z_]/
    if (t == "::") { if (word != "") word = word t; return }
    if (is_name && before == "::" && word != "") { word = word t; return }
    if (word ~ /::/ && word !~ /^[A-Z]/) found_path(word, "", word_line)
    word = ""
    if (t == "use") { in_use = 1; use_number++; prefix[1] = ""; renamed = ""; renaming = 0 }
    else if (is_name && before != "::") { word = t; word_line = FNR }
}

function found_path(name, alias, line) {
    sub(/::$/, "", name)
    sub(/::self$/, "", name)
    import(name, alias, line)
}
