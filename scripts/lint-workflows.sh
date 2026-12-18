#!/bin/sh
# Workflow lint (spec G7): actionlint when available, then the local gates.
#
# actionlint also shellchecks every `run:` block when shellcheck is on PATH.
# Install both in CI (taiki-e/install-action: shellcheck; go install for
# actionlint). Locally, missing actionlint is reported but not fatal so the
# grep-based gates still run.
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

status=0
if command -v actionlint >/dev/null 2>&1; then
    # windows-11-arm is a real GitHub-hosted runner label that actionlint's
    # built-in list does not know yet.
    actionlint -color -ignore 'windows-11-arm' || status=1
else
    echo "lint-workflows: actionlint not on PATH; skipping workflow syntax/shellcheck lint" >&2
    if [ "${REQUIRE_ACTIONLINT:-}" = "1" ]; then
        echo "lint-workflows: REQUIRE_ACTIONLINT=1, so this is a failure" >&2
        status=1
    fi
fi

sh scripts/check-workflow-pins.sh || status=1
sh scripts/check-toolchain-pin.sh || status=1

exit "$status"
