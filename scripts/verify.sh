#!/bin/sh
# The verify loop. Solo's "Tests" process and the verify workflow in CI both run this file,
# so a change that passes here passes there. Add a check here, never to only one of them.
set -eu
CDPATH='' cd -- "$(dirname "$0")/.."

node scripts/check-vite-advisory.mjs
node --test scripts/verify-retry/verify-retry.test.mjs
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
# A crate may build the scheduler's pure core alone. A workspace build always adds the rest.
cargo clippy -p fleet-sched --no-default-features --lib --tests -- -D warnings
cargo test -p fleet-sched --no-default-features
cargo test --workspace
pnpm typecheck
pnpm test
pnpm exec vite build --logLevel warn
node scripts/bundle-size.mjs --check
sh scripts/verify-models.sh
sh integrations/t3/verify.sh
python3 -B -m unittest discover -s integrations/read-checks -p 'test_*.py'
