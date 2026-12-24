# Prints `path\034module` for each inline test module with a changed line, after
# scripts/lib/source-lines.awk and scripts/lib/test-modules.awk. For scripts/stress-changed.sh.

is_new && in_test && !((path SEP test_name) in printed) {
    printed[path SEP test_name] = 1
    print path SEP test_name
}
