# Reads the imports of the Rust files and checks them against scripts/layers.json, for
# scripts/layers.sh, which says what counts as an import. It runs after source-lines.awk.
#   -v files=<file>   the files to read, one per line
#   -v layers=<file>  scripts/layers.json as `<key>\034<line in it>\034<fields...>` lines
# Prints `file\034line\034id\034what\034advice`; the last names an advice of layers.sh, by default the id.
# It must run on macOS awk, mawk and gawk: no regex intervals, no \b, no gensub. Each walks
# `for (key in array)` in an order of its own, so nothing chosen in such a loop may depend on it, and
# layers.sh sorts what is printed. Reading a missing element adds it: ask with `in` first.

BEGIN {
    HOST = "evy-host"
    cycles = steps = uses = ranks = imports = moved = forwards = 0
    DESKTOP = "evy-desktop"
    ROOT = "lib"
    while ((getline entry < files) > 0) add_file(entry)
    for (i = 1; i < ARGC; i++) add_binary_root(ARGV[i])
    while ((getline entry < layers) > 0) {
        split(entry, field, SEP)
        if (field[1] == "order") { ranks++; rank[field[3]] = ranks; order_line[ranks] = field[2]; order_name[ranks] = field[3] }
        if (field[1] == "cycle") { cycles++; listed_line[cycles] = field[2]; listed_crate[cycles] = field[3]; hub[cycles] = field[4]; listed[cycles] = field[5] }
        if (field[1] == "edge") { steps++; step_line[steps] = field[2]; step_name[steps] = field[4] " to " field[5]; step_of[field[3], field[4], field[5]] = steps }
        if (field[1] == "desktop") { uses++; use_line[uses] = field[2]; use_path[uses] = field[3] }
    }
}

# The module a file holds: crates/<crate>/src/a/b.rs and a/b/mod.rs are a::b, and src/lib.rs is "".
function add_file(file,    part, name) {
    ARGV[ARGC++] = file
    split(file, part, "/")
    name = substr(file, length("crates/" part[2] "/src/") + 1)
    crate_of[file] = part[2]
    crates[part[2]] = 1
    # A binary is a crate of its own, and nothing imports it.
    if (name == "main.rs" || name ~ /^bin\//) { is_binary[file] = 1; return }
    sub(/\.rs$/, "", name)
    if (name == "lib") name = ""
    else sub(/\/mod$/, "", name)
    gsub(/\//, "::", name)
    module_of[file] = name
    file_of[part[2], name] = file
}

# The root of a crate is src/lib.rs, or src/main.rs in a crate without one.
function add_binary_root(file,    crate) {
    crate = crate_of[file]
    if (file != "crates/" crate "/src/main.rs" || (crate, "") in file_of) return
    delete is_binary[file]
    module_of[file] = ""
    file_of[crate, ""] = file
}

FNR == 1 {
    in_attribute = hash = pending = skipping = in_use = has_path = 0
    depth = scopes = 0
    scope = path in is_binary ? "" : module_of[path]
    word = before = before_that = ""
    skip_file = 0
}

skip_file { next }

# A string is only its opening quote here, but the name of a feature is needed.
code ~ /feature *= *"/ {
    names = raw
    while (match(code, /feature *= *"/)) {
        start = RSTART; size = RLENGTH
        if (!match(names, /feature *= *"[^"]*"/)) break
        name = substr(names, RSTART, RLENGTH)
        names = substr(names, RSTART + RLENGTH)
        sub(/^[^"]*"/, "", name)
        sub(/"$/, "", name)
        gsub(/[^A-Za-z0-9]/, "_", name)
        code = substr(code, 1, start - 1) "feature_" name substr(code, start + size)
    }
}

{
    rest = code
    while (!skip_file && match(rest, /[A-Za-z_][A-Za-z0-9_]*|::|[^ \t]/)) {
        token = substr(rest, RSTART, RLENGTH)
        rest = substr(rest, RSTART + RLENGTH)
        read_token(token)
        before_that = before
        before = token
    }
}

function read_token(t) {
    if (in_attribute) { attribute(t); return }
    if (!skipping) {
        if (t == "#") { hash = 1; inner = 0; return }
        if (hash && t == "!") { inner = 1; return }
        if (hash && t == "[") { in_attribute = 1; hash = 0; parts = 0; return }
        hash = 0
        if (pending) {
            pending = 0; skipping = 1; has_path = 0
            first = ""; second = ""; visibility = 0; nested = 0; angles = 0
        }
    }
    if (skipping && skip(t)) return
    if (in_use) { use_token(t); return }
    path_token(t)
}

# An attribute, up to its closing bracket. One that is there for tests only hides its item.
function attribute(t) {
    if (t == "[") in_attribute++
    if (t == "]" && --in_attribute == 0) {
        for (at = 1; at < parts; at++) if (part_of[at] == "path" && part_of[at + 1] == "=") has_path = 1
        at = 3
        if (part_of[1] != "cfg" || !tests_only()) return
        if (!inner) pending = 1
        else if (scopes == 0) { skip_file = 1; add_test_module(scope) }
        return
    }
    part_of[++parts] = t
}

# Whether a cfg() predicate holds only where the tests or their support are built.
function tests_only(    name, some, every, one) {
    name = part_of[at++]
    if (part_of[at] != "(" || at > parts) {
        while (at <= parts && part_of[at] != "," && part_of[at] != ")") at++
        return name == "test" || name == "feature_test_support"
    }
    at++; some = 0; every = 1
    while (at <= parts && part_of[at] != ")") {
        one = tests_only()
        if (one) some = 1; else every = 0
        if (part_of[at] == ",") at++
    }
    at++
    return name == "all" ? some : name == "any" ? some && every : 0
}

# Skips one item, statement, field or argument. Returns 0 for a token that is after it.
function skip(t) {
    if (first == "") {
        if (t == "pub") { visibility = 1; return 1 }
        if (visibility == 1 && t == "(") { visibility = 2; return 1 }
        if (visibility == 2) { if (t == ")") visibility = 0; return 1 }
        first = t
        is_item = t ~ /^(use|const|static|let|type|fn|impl|struct|enum|union|mod|trait|async|unsafe|extern)$/
        ends_at_brace = t !~ /^(use|const|static|let|type)$/
    } else if (second == "") {
        second = t
        if (t ~ /^(fn|unsafe|async|extern)$/) ends_at_brace = 1
    }
    if (t ~ /^[{([]$/) nested++
    else if (t ~ /^[])}]$/) {
        if (nested == 0) { skipping = 0; return 0 }
        if (--nested == 0 && t == "}" && ends_at_brace) skipping = 0
    } else if (nested == 0) {
        if (t == "<") angles++
        if (t == ">" && before != "-" && before != "=") angles--
        if (t == ";") {
            if (first == "mod") add_test_module(join(scope, second))
            skipping = 0
        }
        if (t == "," && !is_item && angles <= 0) skipping = 0
    }
    return 1
}

# A binary's modules are not those of the library beside it.
function add_test_module(module) { if (!(path in is_binary)) test_module[crate_of[path], module] = 1 }

function join(module, name) { return module == "" ? name : module "::" name }

function parent(module) { return sub(/::[^:]*$/, "", module) ? module : "" }

# A `use` tree, over any number of lines and braces.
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
    if (word != "") import(prefix[in_use] word, renamed, word_line)
    word = renamed = ""
}

# Everything outside a `use`: module scopes, and the paths code names.
function path_token(t,    is_name) {
    is_name = t ~ /^[A-Za-z_]/
    if (t == "::") { if (word != "") word = word t; return }
    if (is_name && before == "::" && word != "") { word = word t; return }
    if (word ~ /::/ && word !~ /^[A-Z]/) import(word, "", word_line)
    word = ""
    if (t == "mod" && has_path) { moved++; moved_file[moved] = path; moved_line[moved] = FNR }
    if (t ~ /^[;{}]$/ || t == "mod") has_path = 0
    if (t == "use" && before == "pub") { forwards++; forward_file[forwards] = path; forward_line[forwards] = FNR }
    if (t == "use") { in_use = 1; prefix[1] = ""; renamed = ""; renaming = 0; return }
    if (t == "{") {
        depth++
        if (before_that == "mod") { scopes++; scope_depth[scopes] = depth; outer[scopes] = scope; scope = join(scope, before) }
    } else if (t == "}") {
        if (scopes && scope_depth[scopes] == depth) scope = outer[scopes--]
        depth--
    } else if (is_name && before == "crate" && before_that == "extern") import(t, "", FNR)
    else if (is_name && before != "::") { word = t; word_line = FNR }
}

function import(name, alias, line) {
    sub(/::$/, "", name)
    sub(/::self$/, "", name)
    if (alias == "" && in_use) { alias = name; sub(/^.*::/, "", alias) }
    imports++
    from[imports] = path; path_in[imports] = scope; named[imports] = name
    as[imports] = alias; line_of[imports] = line
}

# The path from the root of its crate, or "?" for one that leaves the crate.
function resolve(i, with_aliases,    name, head, base, crate) {
    name = named[i]; base = path_in[i]; crate = crate_of[from[i]]
    if (name ~ /^self::super(::|$)/) name = tail(name)
    head = name; sub(/::.*/, "", head)
    if (head == "crate") return tail(name)
    if (head == "self") return join(base, tail(name))
    if (head == "super") {
        while (name ~ /^super(::|$)/) { base = parent(base); name = tail(name) }
        return name == "" ? base : join(base, name)
    }
    if (with_aliases && as[i] != head && (from[i], head) in alias_of)
        return tail(name) == "" ? alias_of[from[i], head] : join(alias_of[from[i], head], tail(name))
    if ((crate, join(base, head)) in file_of) return join(base, name)
    return "?"
}

function tail(name) { return sub(/^[^:]*::/, "", name) ? name : "" }

function in_tests(crate, module) {
    for (;;) {
        if ((crate, module) in test_module) return 1
        if (module == "") return 0
        module = parent(module)
    }
}

function violation(file, line, id, what, advice) { print file SEP line SEP id SEP what SEP (advice == "" ? id : advice) }

function label(module) { return module == "" ? ROOT : module }

function top(module) { sub(/::.*/, "", module); return label(module) }

END {
    for (i = 1; i < ARGC; i++) {
        file = ARGV[i]
        if (file in is_binary) continue
        crate = crate_of[file]; module = module_of[file]
        if (!in_tests(crate, module)) node[crate, module] = file
    }
    for (i = 1; i <= imports; i++) {
        if (as[i] == "" || as[i] == "*" || from[i] in is_binary) continue
        target = resolve(i, 0)
        if (target != "?") alias_of[from[i], as[i]] = target
    }
    for (i = 1; i <= imports; i++) read_import(i)
    check_order()
    for (crate in crates) check_cycles(crate)
    for (i = 1; i <= cycles; i++) if (!(i in still_there)) check_gone(i)
    check_steps()
    check_api()
    for (i = 1; i <= moved; i++)
        if (moved_file[i] in is_binary || (crate_of[moved_file[i]], module_of[moved_file[i]]) in node)
            violation(moved_file[i], moved_line[i], "L2", "#[path] puts this module\047s file outside the place its name gives", "path")
    for (i = 1; i <= uses; i++)
        if (!(i in is_used)) violation("scripts/layers.json", use_line[i], "L4", DESKTOP " no longer uses evy_host::" use_path[i])
}

function read_import(i,    file, crate, module, target) {
    file = from[i]; crate = crate_of[file]; module = module_of[file]
    if (!(file in is_binary) && !((crate, module) in node)) return
    if (crate == DESKTOP && named[i] ~ /^evy_host(::|$)/) { check_desktop(i); return }
    if (file in is_binary) return
    target = resolve(i, 1)
    if (target == "?") return
    while (target != "" && !((crate, target) in file_of)) target = parent(target)
    if (target == module || !((crate, target) in node) || (crate, module, target) in edge) return
    edge[crate, module, target] = line_of[i]
    next_of[crate, module, ++degree[crate, module]] = target
    if (crate == HOST) check_direction(file, line_of[i], module, target)
}

# L4
function check_desktop(i,    name, k) {
    name = tail(named[i])
    for (k = 1; k <= uses; k++)
        if (name == use_path[k] || index(name, use_path[k] "::") == 1) { is_used[k] = 1; return }
    violation(from[i], line_of[i], "L4", "the desktop uses " named[i] ", which scripts/layers.json does not list")
}

# L2
function check_direction(file, line, module, target) {
    if (module == "" || top(module) == top(target)) return
    if (target != "" && (!(top(module) in rank) || !(top(target) in rank))) return
    if (target != "" && rank[top(target)] < rank[top(module)]) return
    violation(file, line, "L2", module " imports " label(target) ", and " top(target) " is above " top(module))
}

function check_order(    key, part, has, k) {
    for (key in node) {
        split(key, part, SEP)
        if (part[1] != HOST || part[2] == "") continue
        has[top(part[2])] = 1
        if (part[2] !~ /::/ && !(part[2] in rank)) violation(node[key], 1, "L2", "module " part[2] " has no place in the order of scripts/layers.json, above what it imports", "order")
    }
    for (k = 1; k <= ranks; k++)
        if (!(order_name[k] in has)) violation("scripts/layers.json", order_line[k], "L2", "the order lists " order_name[k] ", which is no module of " HOST, "order")
}

# L3. A cycle is a largest set of modules that all reach each other. Its members are sorted by the
# names scripts/layers.json has for them, as layers.sh sorts those.
function check_cycles(crate,    key, part, n, i, j, name, seen, members, size, k) {
    for (key in node) { split(key, part, SEP); if (part[1] == crate) name[++n] = part[2] }
    for (i = 2; i <= n; i++) {
        key = name[i]
        for (j = i - 1; j > 0 && label(name[j]) > label(key); j--) name[j + 1] = name[j]
        name[j + 1] = key
    }
    for (i = 1; i <= n; i++) reach(crate, name[i])
    for (i = 1; i <= n; i++) {
        if (name[i] in seen) continue
        members = ""; size = 0
        split("", inside)
        for (j = i; j <= n; j++)
            if ((crate, name[i], name[j]) in reaches && (crate, name[j], name[i]) in reaches) {
                seen[name[j]] = 1; inside[name[j]] = 1; size++
                members = members (members == "" ? "" : ", ") label(name[j])
            }
        if (size < 2) continue
        for (k = 1; k <= cycles; k++) if (listed_crate[k] == crate && listed[k] == members) break
        if (k <= cycles) still_there[k] = 1
        else report_cycle(crate, members, size)
    }
}

# Inside a listed cycle, each import between two modules that are not its hub is listed too.
function check_steps(    i, k, key, part, both) {
    for (key in edge) {
        split(key, part, SEP)
        for (i = 1; i <= cycles; i++) {
            both = index(", " listed[i] ",", ", " label(part[2]) ",") && index(", " listed[i] ",", ", " label(part[3]) ",")
            if (listed_crate[i] != part[1] || !both || label(part[2]) == hub[i] || label(part[3]) == hub[i]) continue
            k = step_of[i, label(part[2]), label(part[3])]
            if (k) is_step[k] = 1
            else violation(node[part[1], part[2]], edge[key], "L3", label(part[2]) " imports " label(part[3]) ", which scripts/layers.json does not list among the edges of their cycle", "edge")
        }
    }
    for (i = 1; i <= steps; i++)
        if (!(i in is_step)) violation("scripts/layers.json", step_line[i], "L3", "the listed edge " step_name[i] " is not there", "edge")
}

# L4. What api passes on with `pub use` would be out of the desktop's list.
function check_api(    i, file) {
    for (i = 1; i <= forwards; i++) {
        file = forward_file[i]
        if (crate_of[file] == HOST && !(file in is_binary) && (HOST, module_of[file]) in node && top(module_of[file]) == "api")
            violation(file, forward_line[i], "L4", "api passes on another module with `pub use`", "api")
    }
}

function reach(crate, start,    queue, head, last, i, module, target) {
    queue[last = 1] = start
    for (head = 1; head <= last; head++) {
        module = queue[head]
        for (i = 1; i <= degree[crate, module]; i++) {
            target = next_of[crate, module, i]
            if ((crate, start, target) in reaches) continue
            reaches[crate, start, target] = 1
            queue[++last] = target
        }
    }
}

# Names the shortest way round from a module no listed cycle has, which is what joined it.
function report_cycle(crate, members, size,    i, k, n, name, start, queue, head, last, module, target, came, way) {
    n = split(members, name, ", ")
    start = name[1]
    for (i = n; i >= 1; i--) {
        for (k = 1; k <= cycles; k++) if (listed_crate[k] == crate && index(", " listed[k] ",", ", " name[i] ",")) break
        if (k > cycles) start = name[i]
    }
    if (start == ROOT) start = ""
    queue[last = 1] = start
    for (head = 1; head <= last && !(start in came); head++) {
        module = queue[head]
        for (i = 1; i <= degree[crate, module]; i++) {
            target = next_of[crate, module, i]
            if (!(target in inside) || target in came) continue
            came[target] = module
            queue[++last] = target
        }
    }
    module = start; way = label(start)
    do {
        target = module; module = came[module]
        way = label(module) " -> " way
    } while (module != start)
    violation(node[crate, start], edge[crate, start, target], "L3", size " modules import each other in a cycle scripts/layers.json does not list (" way "; all: " members ")")
}

# A listed cycle that grew is reported with its new members. Any other has shrunk or gone.
function check_gone(i,    n, k, name, crate) {
    crate = listed_crate[i]
    n = split(listed[i], name, ", ")
    for (k = 1; k <= n; k++) {
        if (name[k] == ROOT) name[k] = ""
        if (!((crate, name[1], name[k]) in reaches && (crate, name[k], name[1]) in reaches)) break
    }
    if (n > 1 && k > n) return
    violation("scripts/layers.json", listed_line[i], "L3", "the listed cycle of " listed_crate[i] " (" listed[i] ") is not there as listed")
}
