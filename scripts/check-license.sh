#!/usr/bin/env bash
# Asserts licensing requirements (AC26): LICENSE is PolyForm Noncommercial 1.0.0 with the
# Required Notice, and README describes the project as source-available, never "open source".
set -euo pipefail
cd "$(dirname "$0")/.."

fail() { echo "check-license: $*" >&2; exit 1; }

[ -f LICENSE ] || fail "LICENSE missing"
[ -f README.md ] || fail "README.md missing"

head -n 1 LICENSE | grep -qx '# PolyForm Noncommercial License 1.0.0' \
  || fail "LICENSE does not start with the PolyForm Noncommercial License 1.0.0 heading"
grep -qF '<https://polyformproject.org/licenses/noncommercial/1.0.0>' LICENSE \
  || fail "LICENSE lacks canonical PolyForm Noncommercial 1.0.0 URL"
for section in Acceptance 'Copyright License' 'Distribution License' Notices 'Changes and New Works License' \
  'Patent License' 'Noncommercial Purposes' 'Personal Uses' 'Noncommercial Organizations' 'Fair Use' \
  'No Other Rights' 'Patent Defense' Violations 'No Liability' Definitions; do
  grep -qx "## ${section}" LICENSE || fail "LICENSE missing section: ${section}"
done
grep -qx 'Required Notice: Copyright Michel Jung (https://github.com/micheljung/tagdrive)' LICENSE \
  || fail "LICENSE lacks Required Notice line"

grep -qi 'source-available' README.md || fail "README.md must say \"source-available\""
if grep -qiE 'open[- ]source' README.md; then
  fail "README.md must not describe the project as \"open source\""
fi

echo "check-license: OK"
