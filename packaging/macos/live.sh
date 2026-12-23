#!/bin/bash
# The tests that open apps, change the clipboard or measure the process.
# For test machines only. Logs and a screenshot stay in the current folder.
set -uo pipefail

failed=0
run() { # run <log> <package> <test> [more options]
    cargo test --release -p "$2" --lib -- --nocapture "${@:3}" 2>&1 | tee -a "$1.log"
    [ "${PIPESTATUS[0]}" = 0 ] || failed=1
}

cargo test --release --no-run -p lince-source-files -p lince-source-apps -p lince-ui || exit 1

run follow lince-source-files follows_changes
run open lince-source-apps opens_ --ignored
sleep 4
screencapture -x open.png
run memory lince-ui memory --ignored
run memory lince-source-files many_files --ignored

defaults write -g AppleLanguages '("es-CL")'
run spanish lince-source-apps lists_the_apps
defaults delete -g AppleLanguages
grep -q "Calculadora | /System/Applications/Calculator.app" spanish.log || {
    echo "FAIL  names are not in Spanish"
    failed=1
}
exit $failed
