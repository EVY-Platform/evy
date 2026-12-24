# Finds the checks that the steps of the workflows run, for rule B2 in scripts/rules.sh. Prints
# `file\034line\034name` for each name after `--only`, and an empty name for a command that runs
# scripts/check.sh in another way than
#
#   scripts/check.sh --only <name>... [other flags] [| tee -a "$GITHUB_STEP_SUMMARY"]
#
# That is the whole command: beside `||`, `;`, `if` or a variable set in front of it, a failure can go
# unseen. It is a `run:` value, or one line of it; a line that ends in a backslash and those of a
# folded `run: >` go on. The names end at the next word that starts with `-` or a quote. Only the
# `run:` of a step counts, and a comment does not.

BEGIN { SEP = "\034" }

FNR == 1 { end_command(); block = ""; in_steps = 0; file = FILENAME; sub(/^\.\//, "", file) }

{ sub(/\r$/, ""); match($0, /^ */); indent = RLENGTH }

block != "" && ($0 ~ /^ *$/ || indent > block_indent) {
    if (block == "run") command_line($0)
    next
}

block != "" { end_command(); block = "" }

/^ *(#.*)?$/ { next }

/^ *steps: *(#.*)?$/ { in_steps = 1; item = -1; next }

{
    match($0, /^ *(- +)?/)
    column = RLENGTH
    text = substr($0, column + 1)
    if (in_steps && column > indent && item < 0) { item = indent; key = column }
    if (in_steps && (indent < item || (indent == item && column == indent))) in_steps = 0
    is_run = in_steps && column == key && text ~ /^run:/
    if (text ~ /^[A-Za-z0-9_-]+: *[|>][-+0-9]* *(#.*)?$/) {
        block = is_run ? "run" : "other"
        folded = text ~ /: *>/
        block_indent = column
    } else if (is_run) {
        sub(/^run: */, "", text)
        if (match(text, /^("[^"]*"|\047[^\047]*\047)/)) text = substr(text, 2, RLENGTH - 2)
        folded = 0
        command_line(text)
        end_command()
    }
}

END { end_command() }

function command_line(line) {
    sub(/^ +/, "", line)
    if (line == "") { end_command(); return }
    if (line ~ /^#/) return
    if (command == "") at = FNR
    command = command (command == "" ? "" : " ") line
    if (!folded && !sub(/\\$/, "", command)) end_command()
}

function end_command(    line, word, n, i, names, name, is_name, is_plain) {
    line = command
    command = ""
    sub(/ #.*$/, "", line)
    if (line !~ /scripts\/check\.sh/) return
    sub(/ *\| *tee -a "?\$GITHUB_STEP_SUMMARY"? *$/, "", line)
    n = split(line, word, " ")
    is_plain = word[1] == "scripts/check.sh" && line !~ /[;&|<>()`]/
    for (i = 2; i <= n; i++) {
        if (word[i] ~ /^[-"]/) is_name = word[i] == "--only"
        else if (is_name && word[i] ~ /^[a-z][a-z0-9-]*$/) name[++names] = word[i]
        else if (is_name) is_plain = 0
    }
    if (!is_plain || !names) { print file SEP at SEP; return }
    for (i = 1; i <= names; i++) print file SEP at SEP name[i]
}
