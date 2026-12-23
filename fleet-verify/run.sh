#!/bin/sh
# Starts the service. The desktop app does not need to run. Secrets come from the secret store at start.
set -eu
here=$(CDPATH='' cd -- "$(dirname "$0")" && pwd)
: "${FLEET_VERIFY_CONFIG:?Set FLEET_VERIFY_CONFIG to the private config file}"
config=$(CDPATH='' cd -- "$(dirname "$FLEET_VERIFY_CONFIG")" && pwd)/$(basename "$FLEET_VERIFY_CONFIG")
cd /
# The secret store starts the program with a clean environment, so the config path goes on the command line.
exec hush run -n --project "API Keys" \
  --secret FLEET_VERIFY_APP_KEY --secret FLEET_VERIFY_WEBHOOK_SECRET \
  --secret "${FLEET_VERIFY_MODEL_KEY:-CLIPROXYAPI_KEY_CLAUDE_CODE}=ANTHROPIC_AUTH_TOKEN" \
  -- env "FLEET_VERIFY_CONFIG=$config" bun "$here/src/server.ts"
