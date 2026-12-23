#!/bin/sh
# Starts the service. The desktop app does not need to run. Secrets come from the secret store at start.
set -eu
CDPATH='' cd -- "$(dirname "$0")"
: "${FLEET_VERIFY_CONFIG:?Set FLEET_VERIFY_CONFIG to the private config file}"
exec hush run -n --project "API Keys" \
  --secret FLEET_VERIFY_APP_KEY --secret FLEET_VERIFY_WEBHOOK_SECRET \
  --secret "${FLEET_VERIFY_MODEL_KEY:-CLIPROXYAPI_KEY_CLAUDE_CODE}=ANTHROPIC_AUTH_TOKEN" \
  -- bun src/server.ts
