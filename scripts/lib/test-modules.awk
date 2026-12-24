# Follows the inline `#[cfg(test)]` modules of Rust files. It runs after scripts/lib/source-lines.awk
# and before the program that uses it: scripts/lib/rules.awk or scripts/lib/changed-tests.awk.
# It sets, for each line:
#   in_test      whether the line is in an inline test module, its first and last lines included
#   test_name    the module's name
#   test_line    the line it starts on
#   test_ends    whether this line closes it
# rustfmt closes a module at the indent of its `mod`.

FNR == 1 { in_test = test_ends = test_attribute = 0 }

path ~ /\.rs$/ { follow_test_module() }

function follow_test_module() {
    if (test_ends) in_test = test_ends = 0
    if (in_test) {
        if (index(code, closing_brace) == 1) test_ends = 1
    } else if (code ~ /^[ \t]*#\[cfg\((test|(all|any)\(.*test[,)].*)\)?\]/) test_attribute = 1
    else if (test_attribute && code ~ /^[ \t]*(pub(\([a-z ]+\))? )?mod [A-Za-z0-9_]+ \{$/) {
        in_test = 1
        test_attribute = 0
        test_line = FNR
        test_name = code
        sub(/^.*mod /, "", test_name)
        sub(/ \{$/, "", test_name)
        match(code, /^[ \t]*/)
        closing_brace = substr(code, 1, RLENGTH) "}"
    } else if (code !~ /^[ \t]*(#\[.*)?$/) test_attribute = 0
}
