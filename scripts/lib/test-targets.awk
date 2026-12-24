# Finds the tests that changed files stand for, for scripts/stress-changed.sh. Reads each manifest, each
# root file of a test binary, each tests/support/mod.rs and each file with a #[path] once, then the
# changes, and prints lines of tab-separated fields:
#   target  <package>  <kind: lib, bin, test or *>  <binary or *>  <module path>  <file>  <changed or shared>
#   file    <file>     a changed test file, which has to have tests somewhere
# -v test_files=<file> lists the changed .rs files, and those that read a changed fixture.
# -v modules=<file> lists the inline test modules with a changed line as `path\034module`.
# -v pattern=<regex> is what a test file is (TEST_FILE in scripts/lib/common.sh).

FNR == 1 {
    file = FILENAME
    crate = crate_of(file)
    declared = ""
    is_root = file ~ /^crates\/[^\/]+\/tests\/[^\/]+\.rs$/
    is_support = file ~ /^crates\/[^\/]+\/tests\/support\/mod\.rs$/
    if (is_root) root[++roots] = file
}

file ~ /Cargo\.toml$/ {
    if (/^name = "/ && !(crate in package)) {
        package[crate] = $0
        gsub(/^name = "|".*$/, "", package[crate])
        crates[++manifests] = crate
    }
    if (match($0, /^[A-Za-z0-9_-]+/)) uses[crate, substr($0, 1, RLENGTH)] = 1
    next
}

is_root && /evy-fake-agent/ { runs_fake[file] = 1 }
is_root && /^(pub(\(crate\))? )?mod support;/ { has_support[file] = 1 }
is_support && match($0, /mod [A-Za-z0-9_]+;/) { in_support[crate, substr($0, RSTART + 4, RLENGTH - 5)] = 1 }

# #[path = "a/b.rs"], then `mod c;`: the file is the module c of this file, wherever it lies.
/^[ \t]*#\[path = "/ {
    declared = $0
    gsub(/^[ \t]*#\[path = "|".*$/, "", declared)
    declared = resolved(file, declared)
    if (is_root) takes[file, declared] = 1
    next
}
declared != "" && match($0, /mod [A-Za-z0-9_]+;/) {
    declared_in[declared] = file
    declared_as[declared] = substr($0, RSTART + 4, RLENGTH - 5)
}
declared != "" && !/^[ \t]*(#\[|\/\/|$)/ { declared = "" }

END {
    while ((getline file < test_files) > 0) test_file(file)
    while ((getline text < modules) > 0) {
        split(text, part, "\034")
        source_target(part[1], part[2])
    }
}

function crate_of(path,    part) {
    split(path, part, "/")
    return part[1] "/" part[2]
}

# The path a file names, from the folder it is in.
function resolved(from, path) {
    sub(/[^\/]*$/, "", from)
    path = from path
    while (match(path, /[^\/]+\/\.\.\//)) path = substr(path, 1, RSTART - 1) substr(path, RSTART + RLENGTH)
    return path
}

function target(of, kind, name, module, tier) {
    print "target\t" package[of] "\t" kind "\t" name "\t" module "\t" file "\t" tier
}

# The module a path below a crate's src/, or below the folder of a test binary, is by its place.
function module_of(path) {
    sub(/\.rs$/, "", path)
    sub(/\/mod$/, "", path)
    if (path ~ /^(lib|main|mod)?$/) return ""
    gsub(/\//, "::", path)
    return path
}

function join(outer, inner) { return outer (outer != "" && inner != "" ? "::" : "") inner }

# What a file under crates/<package>/src compiles into; `inner` is a module inside it.
function source_target(path, inner,    of, rest, name) {
    file = path
    of = crate_of(path)
    # The file that declares it has the module's path. It can be declared with #[path] itself.
    while (path in declared_in) {
        inner = join(declared_as[path], inner)
        path = declared_in[path]
    }
    rest = path
    sub(/^crates\/[^\/]+\/src\//, "", rest)
    if (rest == "main.rs") target(of, "bin", "*", inner, "changed")
    else if (rest ~ /^bin\//) {
        name = substr(rest, 5)
        rest = ""
        if (match(name, /\//)) { rest = substr(name, RSTART + 1); name = substr(name, 1, RSTART - 1) }
        sub(/\.rs$/, "", name)
        target(of, "bin", name, join(module_of(rest), inner), "changed")
    } else target(of, "lib", "*", join(module_of(rest), inner), "changed")
}

# The test binaries that take the changed file in.
function shared(how,    i, at) {
    for (i = 1; i <= roots; i++) {
        at = root[i]
        if (crate_of(at) != crate_of(file)) continue
        if ((how == "fake" && at in runs_fake) || (how == "support" && at in has_support) || ((at, file) in takes)) {
            sub(/^.*\//, "", at); sub(/\.rs$/, "", at)
            target(crate_of(file), "test", at, "", "shared")
        }
    }
}

function test_file(path,    of, rest, name, i) {
    of = crate_of(path)
    if (path !~ pattern) {
        # By name, as nothing in the tests names these files: the fake runtime and its program, which
        # the tests that name the program run.
        shared(path ~ /^crates\/[^\/]+\/src\/(runtime\/fake\.rs|bin\/evy-fake-agent\/.*)$/ ? "fake" : "")
        return
    }
    print "file\t" path
    if (path ~ /^crates\/test-support\//) {
        target(of, "*", "*", "", "shared")
        for (i = 1; i <= manifests; i++) if ((crates[i], package[of]) in uses) target(crates[i], "*", "*", "", "shared")
        return
    }
    if (path ~ /^crates\/[^\/]+\/src\//) { source_target(path, ""); return }
    rest = path
    sub(/^crates\/[^\/]+\/tests\//, "", rest)
    name = rest
    if (rest ~ /^support\//) {
        sub(/^.*\//, "", name); sub(/\.rs$/, "", name)
        shared(name == "mod" || (of, name) in in_support ? "support" : "")
        return
    }
    sub(/\/.*$/, "", name)
    if (rest == name) { sub(/\.rs$/, "", name); rest = "" }
    else if (path in declared_in && declared_in[path] == of "/tests/" name ".rs") rest = declared_as[path]
    else { sub(/^[^\/]*\//, "", rest); rest = module_of(rest) }
    target(of, "test", name, rest, "changed")
}
