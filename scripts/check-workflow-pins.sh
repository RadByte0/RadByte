#!/bin/sh
# Supply-chain pin gate (spec G7).
#
# Every `uses:` in a workflow must reference a full 40-hex commit SHA and
# carry a trailing comment naming the human-readable version. Local actions
# (./path) are exempt; container images must be digest-pinned.
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

status=0
for file in .github/workflows/*.yml; do
    [ -f "$file" ] || continue
    awk -v file="$file" '
        function bad(msg) { printf "%s:%d: %s: %s\n", file, NR, msg, $0; failed = 1 }
        /^[[:space:]]*(-[[:space:]]+)?uses:/ {
            ref = $0
            sub(/.*uses:[[:space:]]*/, "", ref)
            sub(/[[:space:]]*#.*/, "", ref)
            sub(/[[:space:]]+$/, "", ref)

            if (ref ~ /^\.\//) {
                # Local composite action: no pin possible.
            } else if (ref ~ /^docker:\/\//) {
                at = index(ref, "@sha256:")
                if (at == 0 || length(substr(ref, at + 8)) != 64) bad("container image is not pinned by sha256 digest")
            } else {
                at = index(ref, "@")
                if (at == 0 || length(substr(ref, at + 1)) != 40 || substr(ref, at + 1) !~ /^[0-9a-f]+$/) {
                    bad("uses is not a full commit SHA")
                } else if ($0 !~ /#.*[^[:space:]]/) {
                    bad("uses is missing a version comment")
                }
            }
        }
        END { exit failed }
    ' "$file" || status=1
done

[ "$status" -eq 0 ] && echo "workflow-pins: ok (all uses pinned by SHA with a version comment)"
exit "$status"
