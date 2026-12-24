#!/bin/sh
# Always validate the patch format, Python syntax, and offline update-path tests.
# Exercise T3 only in a prepared, disposable checkout.
set -eu
CDPATH='' cd -- "$(dirname "$0")/../.."
git apply --numstat integrations/t3/automatic.patch >/dev/null
git apply --numstat integrations/t3/nightly.patch >/dev/null
python3 -c 'import ast, pathlib
for p in sorted(pathlib.Path("integrations/t3").rglob("*.py")):
    ast.parse(p.read_text(), str(p))'
python3 -B -m unittest discover -s integrations/t3 -p 'test_*.py'
if [ -z "${T3_SOURCE:-}" ]; then
  echo "Set T3_SOURCE to run the linked T3 proof. Patch, script syntax, and offline update tests passed."
  exit 0
fi
expected_commit="${T3_EXPECTED_COMMIT:-$(python3 -c 'import json; print(json.load(open("integrations/t3/release.json"))["commit"])')}"
test "$(git -C "$T3_SOURCE" rev-parse HEAD)" = "$expected_commit"
git -C "$T3_SOURCE" apply --reverse --check "$PWD/integrations/t3/automatic.patch"
unset FLEET_HOLDOUT FLEET_NO_RESTART FLEET_LOST_REPLY FLEET_CANCEL FLEET_WITHDRAW PYTHONOPTIMIZE
for variant in default FLEET_HOLDOUT FLEET_NO_RESTART FLEET_LOST_REPLY FLEET_CANCEL FLEET_WITHDRAW; do
  echo "Running T3 proof ($variant)"
  result=$(env "T3_EXPECTED_COMMIT=$expected_commit" "$variant=1" python3 integrations/t3/proof/run.py)
  printf '%s\n' "$result"
  test "$(printf '%s\n' "$result" | tail -1)" = 0
done
