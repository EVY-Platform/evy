# The rules of scripts/rules.sh that read one line at a time, after scripts/lib/source-lines.awk
# and scripts/lib/test-modules.awk.
# Each is a function; `report` prints a violation as `file\034line\034id\034what`.
#
# TEST_FILE in the environment is the pattern of scripts/lib/common.sh for test files (T3).
# -v upstream=<file> lists the files of docs/upstream (W4).
# -v counts=<file> receives, for W3 and S2, `lines\034path\034<n>` for each file and
# `<kind>\034path\034<n>\034<line of the last>` for each kind of suppression in it.
# -v count_only=1 writes the counts and checks nothing.

# The limits are stated in docs/rules.md too; scripts/rules-test.sh compares them.

BEGIN {
    max_header_lines = 15
    max_test_module_lines = 300
    header_columns = 100
    # The two patterns of F1 that match every result.
    ok = "Ok\\((_|\\(\\)|\\.\\.)\\)"
    err = "Err\\((_|\\.\\.)\\)"
    any_result = "(" ok " \\| " err "|" err " \\| " ok ")"
    while ((getline entry < upstream) > 0) is_upstream[entry] = 1
}

{
    rust = path ~ /\.rs$/
    lines[path] = FNR
    suppressions()
    if (count_only) next
    module_header()
    test_module()
    if (rust) {
        discarded_result()
        long_path()
        environment_read()
    }
    if (is_new) banned_words()
    workaround()
    if (comment != "") {
        marker()
        if (is_new) history()
        if (kind == "plain" && code ~ /^[ \t]*$/) commented_out_code()
    }
}

END {
    end_header()
    for (file in lines) print "lines" SEP file SEP lines[file] > counts
    for (entry in suppressed) print entry SEP suppressed[entry] SEP suppressed_at[entry] > counts
}

function report_at(file, line, id, what) {
    if (!count_only) print file SEP line SEP id SEP what
}

function report(id, what) { report_at(path, FNR, id, what) }

# C1
function marker() {
    if ((" " comment " ") ~ /[^A-Za-z0-9_](TODO|FIXME|HACK|XXX)[^A-Za-z0-9_]/ && comment !~ /https?:\/\//)
        report("C1", "TODO, FIXME, HACK or XXX without a link")
}

# C2
function history(    text) {
    text = " " tolower(comment) " "
    # After a form of "be" the phrase describes the code, as in "the key is used to sign".
    gsub(/[^a-z](is|are|was|were|be|been|being) (only |also )?used to[^a-z]/, " ", text)
    if (match(text, /[^a-z](previously|used to|no longer|now we)[^a-z]/))
        report("C2", "comment tells the history of the code (\"" substr(text, RSTART + 1, RLENGTH - 2) "\")")
}

# C3. A longer line counts as the lines it would wrap to, so joining lines does not shorten a header.
function module_header() {
    if (rust && kind == "doc" && raw ~ /^[ \t]*\/\/!/) {
        if (header && path != header_path) end_header()
        if (!header) {
            header_path = path
            header_line = FNR
        }
        header += 1 + int((length(raw) - 1) / header_columns)
    } else if (header) end_header()
}

function end_header() {
    if (header > max_header_lines)
        report_at(header_path, header_line, "C3", "module header is " header " lines (limit " max_header_lines ")")
    header = 0
}

# C4. Only shapes that prose does not take: a line that is a whole statement of its language.
# Ruff's ERA001 checks Python.
function commented_out_code(    text, found) {
    text = comment
    sub(/^(\/\/|#|--|\/\*)[ \t]*/, "", text)
    sub(/[ \t]+$/, "", text)
    if (lang == "rs" || lang == "js")
        found = text ~ /^(pub(\([a-z]+\))? )?(let|const|static|var|type) .*=.*[;{(]$/ ||
            text ~ /^(pub(\([a-z]+\))? )?use [A-Za-z0-9_]+(::.*)?;$/ ||
            text ~ /^(pub(\([a-z]+\))? )?mod [a-z0-9_]+( \{|;)$/ ||
            text ~ /^(pub(\([a-z]+\))? )?(async |unsafe )*(fn|function) [A-Za-z0-9_]+[(<]/ ||
            text ~ /^(pub(\([a-z]+\))? )?(struct|enum|trait|impl|class|interface)[ <].*\{$/ ||
            text ~ /^(import|export) .*[({"].*;$/ ||
            text ~ /^(\} )?(if|for|while|match|else|loop)( .*)? \{$/ ||
            text ~ /^return( [^ ]+|.*[()].*)?;$/ ||
            text ~ /^\}+[;,)]*$/ ||
            text ~ /^#!?\[.*\]$/ ||
            text ~ /^\.?[A-Za-z_][A-Za-z0-9_.:]*!?\(.*\)(\.await)?\??;$/ ||
            text ~ /^\*?[A-Za-z_][A-Za-z0-9_.]* [-+*]?= .*;$/
    else if (lang == "sh")
        found = text ~ /^(local |export |readonly )?[A-Za-z_][A-Za-z0-9_]*=([^ ]*|["$].*)$/ ||
            text ~ /^(if|while|elif) .*; then$/ || text ~ /^(for|while) .*; do$/ ||
            text ~ /^(fi|done|esac)$/ || text ~ /^(echo|printf) ["$\047]/
    else if (path ~ /\.(yml|yaml)$/)
        found = text ~ /^(- )?(uses|run|name|with|env):( [^ ]+)?$/ || text ~ /^- (uses|run|name): /
    else if (path ~ /\.toml$/) found = text ~ /^[A-Za-z0-9_.-]+ = (["\[{0-9].*|true|false)$/
    else if (lang == "sql") found = text ~ /^(SELECT|INSERT|UPDATE|DELETE|CREATE|DROP|ALTER) .*[;(]$/
    if (found) report("C4", "commented-out code")
}

# W2, and the counts of W3
function suppressions(    text, found, above) {
    if (rust) {
        rust_suppressions()
        return
    }
    # The reason may be the comment line above, where shellcheck directives have it.
    above = (FNR > 1 && code ~ /^[ \t]*$/) ? reason : ""
    reason = ""
    if (comment == "") return
    if (code ~ /^[ \t]*$/ && raw !~ /^#!/ && comment !~ /shellcheck (disable|shell|source)=/) reason = comment
    text = comment
    found = suppressed_by("shellcheck", gsub(/shellcheck disable=[A-Za-z0-9,-]+/, " ", text))
    found += suppressed_by("noqa", gsub(/(ruff: |flake8: )?noqa(: ?[A-Z]+[0-9]+([, ]+[A-Z]+[0-9]+)*)?/, " ", text))
    found += suppressed_by("biome-ignore", gsub(/biome-ignore(-all|-start|-end)? [A-Za-z\/]+(\([^)]*\))?:?/, " ", text))
    found += suppressed_by("type: ignore", gsub(/ty(pe)?: ignore(\[[^]]*\])?/, " ", text))
    found += suppressed_by("@ts-ignore", gsub(/@ts-(ignore|expect-error|nocheck)/, " ", text))
    if (match(text, /eslint-disable(-next-line|-line)?/)) {
        found += suppressed_by("eslint-disable", 1)
        # The rules come first; eslint takes what follows `--` as the reason.
        text = (text ~ / -- /) ? substr(text, index(text, " -- ")) : ""
    }
    if (!found) return
    reason = ""
    if ((text above) !~ /[A-Za-z][A-Za-z][A-Za-z]/) report("W2", "suppression without a reason")
}

function suppressed_by(name, n) {
    if (n) {
        suppressed[name SEP path] += n
        suppressed_at[name SEP path] = FNR
    }
    return n
}

# The `#![expect(clippy::unwrap_used, reason = "...")]` that heads a test file or a tool under
# src/bin is not counted: each new one needs it. rustfmt writes it on one line or on four.
function rust_suppressions(    text) {
    if (FNR == 1) heading = in_cfg_attr = 0
    if (heading == 1) heading = (code ~ /^[ \t]*clippy::unwrap_used,$/) ? 2 : count_heading()
    else if (heading == 2) heading = (code ~ /^[ \t]*(reason = .*|\)\])$/) ? 0 : count_heading()
    text = code
    if (path ~ /^crates\/[^\/]+\/(tests|src\/bin)\// && code ~ /^#!\[expect\(/) {
        if (code ~ /^#!\[expect\($/) heading = 1
        if (heading || code ~ /^#!\[expect\(clippy::unwrap_used, reason = "+\)\]$/) return
    }
    suppressed_by("#[allow]", gsub(/#!?\[allow\(/, "", text))
    suppressed_by("#[expect]", gsub(/#!?\[expect\(/, "", text))
    suppressed_by("mutants::skip", gsub(/(^|[^A-Za-z0-9_])mutants::skip/, "", text))
    # rustfmt writes a long cfg_attr over several lines, up to a line with `)]`.
    if (match(text, /#!?\[cfg_attr\(/)) {
        in_cfg_attr = 1
        text = substr(text, RSTART + RLENGTH)
    }
    if (!in_cfg_attr) return
    text = " " text
    suppressed_by("#[allow]", gsub(/[^A-Za-z0-9_]allow\(/, "", text))
    suppressed_by("#[expect]", gsub(/[^A-Za-z0-9_]expect\(/, "", text))
    if (text ~ /\)\]/) in_cfg_attr = 0
}

function count_heading() {
    suppressed_by("#[expect]", 1)
    return 0
}

# W4. The tag comes first; the rest of its comment block may use the word.
function workaround(    file) {
    if (comment == "" || FNR == 1) tagged = 0
    if (comment == "") return
    if (match(comment, /WORKAROUND\([^)]*\)/)) {
        tagged = 1
        file = substr(comment, RSTART + 11, RLENGTH - 12)
        if (!(file in is_upstream)) report("W4", "WORKAROUND(" file ") does not name a file in docs/upstream")
    } else if (!tagged && tolower(comment) ~ /work(s|ed|ing)?[- ]?around/) report("W4", "workaround without its tag")
}

# F1. Clippy checks the plain forms of a discarded result; these patterns hide one from it.
function discarded_result() {
    if (code ~ ("let \\(" any_result "\\) =") || code ~ (any_result " => (\\{ *\\}|\\(\\))"))
        report("F1", "a pattern that discards a result")
}

# F2. The files that have to name the words are left out.
function banned_words(    text, word) {
    if (path ~ /^(docs\/rules\.md|AGENTS\.md|scripts\/lib\/rules\.awk|scripts\/rules-test\.sh)$/) return
    text = " " raw " "
    # Someone else's method, and a loop over a variable called now.
    gsub(/\.fallback\(/, " ", text)
    if (lang != "text") gsub(/for now in /, " ", text)
    if (match(text, /[Ff]allback|FALLBACK|[^A-Za-z]([Dd]egraded|DEGRADED|[Bb]est[- ][Ee]ffort|[Ff]or now|[Cc]arry on without|[Ff]alls back|[Ff]all back to|[Ff]alling back)[^A-Za-z]/)) {
        word = substr(text, RSTART, RLENGTH)
        gsub(/^[^A-Za-z]|[^A-Za-z]$/, "", word)
        report("F2", "\"" word "\" in changed code")
    }
}

# T7
function test_module(    size) {
    if (!test_ends) return
    size = FNR - test_line + 1
    if (size > max_test_module_lines)
        report_at(path, test_line, "T7", "inline test module is " size " lines (limit " max_test_module_lines ")")
}

# T3. No line can tell a read that configures a test from one that decides whether it runs, so test
# code reads no variable at all: crates/test-support/src/environment.rs does, and hands out values
# or panics. `env!` is a constant of the build.
function environment_read() {
    if (path == "crates/test-support/src/environment.rs") return
    if (!in_test && path !~ ENVIRON["TEST_FILE"]) return
    if (code ~ /(^|[^A-Za-z0-9_])(env::(\{.*)?(var|vars|var_os|vars_os)|option_env!)([^A-Za-z0-9_]|$)/)
        report("T3", "test code reads the environment")
}

# L5; rustc checks its other half, unreachable_pub.
function long_path() {
    if (code ~ /super::super(::|;)/) report("L5", "super::super:: path")
}
