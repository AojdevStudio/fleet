// The native boundary. fixture.tsx imports this module first, so the Tauri IPC mock is in place before
// src/lib/tauri.ts checks whether it runs in the desktop app. The form and `commands` stay real down to the IPC call.
// Each set_machine_preferences request is appended to #writes as JSON, where spec.ts reads it. Nothing reaches a machine.
import { mockIPC } from "@tauri-apps/api/mocks";

const writes = document.body.appendChild(document.createElement("output"));
writes.id = "writes";
writes.dataset.list = "[]";

mockIPC((cmd, payload) => {
  // A successful save also emits config-updated for other windows. That is a notification, not a write.
  if (cmd === "plugin:event|emit") return null;
  writes.dataset.list = JSON.stringify([...JSON.parse(writes.dataset.list ?? "[]"), { cmd, payload }]);
  return null;
});
