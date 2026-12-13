#!/bin/sh
# Always validate the patch format. Exercise T3 only in a prepared, disposable checkout.
set -eu
CDPATH='' cd -- "$(dirname "$0")/../.."
git apply --numstat integrations/t3/automatic.patch >/dev/null
python3 -c 'import ast, pathlib
for p in pathlib.Path("integrations/t3/proof").glob("*.py"):
    ast.parse(p.read_text(), str(p))'
if [ -z "${T3_SOURCE:-}" ]; then
  echo "Set T3_SOURCE to run the linked T3 proof. Only patch and script syntax checked."
  exit 0
fi
test "$(git -C "$T3_SOURCE" rev-parse HEAD)" = 96c6ba208955336e6b230b75474db45d8db8ac05
git -C "$T3_SOURCE" apply --reverse --check "$PWD/integrations/t3/automatic.patch"
unset FLEET_HOLDOUT FLEET_NO_RESTART FLEET_LOST_REPLY FLEET_CANCEL FLEET_WITHDRAW PYTHONOPTIMIZE
for variant in default FLEET_HOLDOUT FLEET_NO_RESTART FLEET_LOST_REPLY FLEET_CANCEL FLEET_WITHDRAW; do
  echo "Running T3 proof ($variant)"
  result=$(env "$variant=1" python3 integrations/t3/proof/run.py)
  printf '%s\n' "$result"
  test "$(printf '%s\n' "$result" | tail -1)" = 0
done
