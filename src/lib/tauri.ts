/**
 * Typed wrappers over Tauri commands and events.
 *
 * Outside Tauri (plain `pnpm dev` in a browser) everything is served from the
 * demo fixture so layouts can be iterated on; the view is marked `demo`.
 */
import type { AppConfig } from "../bindings/AppConfig";
import type { FleetBrokerTestSummary } from "../bindings/FleetBrokerTestSummary";
import type { FleetView } from "../bindings/FleetView";
import type { FleetMachineEvent } from "../bindings/FleetMachineEvent";
import type { ChangeRequest } from "../bindings/ChangeRequest";
import type { ChangeSecrets } from "../bindings/ChangeSecrets";
import type { ReviewView } from "../bindings/ReviewView";
import type { GhStatus } from "../bindings/GhStatus";
import type { OrgAuth } from "../bindings/OrgAuth";
import type { RepoScope } from "../bindings/RepoScope";
import type { T3Handoff } from "../bindings/T3Handoff";
import type { T3Status } from "../bindings/T3Status";
import type { FleetChecksRead } from "../bindings/FleetChecksRead";
import type { FleetProjectsRead } from "../bindings/FleetProjectsRead";
import { previewChecks, previewFleet, previewProjects } from "./preview";

const previewConfigEvents = new EventTarget();

export const isTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

/** Live data in the desktop app, where commands can act on it. */
export function isLive(view: FleetView): boolean {
  return isTauri && view.source === "live";
}

async function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (!isTauri) throw new Error(`"${cmd}" is only available in the desktop app`);
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<T>(cmd, args);
}

/** Notify every window only after a settings mutation succeeds. */
async function updateConfig(cmd: string, args?: Record<string, unknown>): Promise<void> {
  await invoke<void>(cmd, args);
  // A notification failure must not turn a completed save into a reported failure.
  await emitEvent("config-updated").catch((error) => console.error("Couldn't notify settings listeners", error));
}

export const commands = {
  getFleet: (): Promise<FleetView> => (isTauri ? invoke("get_fleet") : Promise.resolve(previewFleet())),
  getConfig: (): Promise<AppConfig> =>
    isTauri ? invoke("get_config") : Promise.resolve({ orgs: [], machinePreferences: {}, demoMode: true, localApi: false, desktopNotifications: false, seeThrough: 50, inventoryPath: null, slopalyticsUrl: null, t3Project: null, broker: null }),
  readProjects: (): Promise<FleetProjectsRead> => (isTauri ? invoke("read_projects") : Promise.resolve({ settingsRevision: previewFleet().settingsRevision, view: previewProjects() })),
  /** The last saved health and drift answer. Reads one local file and asks no machine. */
  readChecks: async (): Promise<FleetChecksRead> => (isTauri ? invoke("read_checks") : { settingsRevision: previewFleet().settingsRevision, view: await previewChecks() }),
  refreshNow: () => invoke<void>("refresh_now"),
  addOrg: (login: string, auth: OrgAuth, token: string | null, repoScope: RepoScope) =>
    updateConfig("add_org", { login, auth, token, repoScope }),
  getGhStatus: (): Promise<GhStatus> =>
    isTauri
      ? invoke("get_gh_status")
      : Promise.resolve({ installed: false, path: null, host: "github.com", login: null, scopes: [], missingRunnersScope: false, problem: "Only in the desktop app", fix: null }),
  useGhForOrg: (login: string) => updateConfig("use_gh_for_org", { login }),
  updateOrgToken: (login: string, token: string) => updateConfig("update_org_token", { login, token }),
  setOrgScope: (login: string, repoScope: RepoScope) => updateConfig("set_org_scope", { login, repoScope }),
  removeOrg: (login: string) => updateConfig("remove_org", { login }),
  setMachinePreferences: (id: string, displayName: string, description: string) =>
    updateConfig("set_machine_preferences", { id, displayName, description }),
  setDemoMode: (on: boolean) => updateConfig("set_demo_mode", { on }),
  setSeeThrough: (level: number) => updateConfig("set_see_through", { level }),
  setT3Project: (project: string | null) => updateConfig("set_t3_project", { project }),
  getT3Status: (): Promise<T3Status> =>
    isTauri
      ? invoke("get_t3_status")
      : Promise.resolve({ installed: false, t3Path: null, resolvedProject: null, usingOverride: false, problem: "Only in the desktop app" }),
  /** Both blank removes the setting. */
  setBrokerSetting: (address: string, tokenFile: string) => updateConfig("set_broker_setting", { address, tokenFile }),
  testBrokerSetting: (address: string, tokenFile: string): Promise<FleetBrokerTestSummary> =>
    invoke("test_broker_setting", { address, tokenFile }),
  setHostEnabled: (hostId: string, enabled: boolean) => invoke<void>("set_host_enabled", { hostId, enabled }),
  pickTokenFile: (): Promise<string | null> => invoke("pick_token_file"),
  pickFolder: (): Promise<string | null> => invoke("pick_folder"),
  revealInventoryFile: () => invoke<void>("reveal_inventory_file"),
  // Fleet's only GitHub write: adds or removes fleet-priority on a job's pull request.
  setPullRequestPriority: (org: string, repo: string, number: number, prioritized: boolean) =>
    invoke<void>("set_pull_request_priority", { org, repo, number, prioritized }),
  setMachineMaintenance: (id: string, paused: boolean) => invoke<void>("set_machine_maintenance", { id, paused }),
  clearIssue: (id: string, fingerprint: string) => invoke<void>("clear_issue", { id, fingerprint }),
  restoreIssue: (id: string) => invoke<void>("restore_issue", { id }),
  getMonitoringEvents: (machineKey: string | null, before: string | null) =>
    invoke<FleetMachineEvent[]>("get_monitoring_events", { machineKey, before }),
  setDesktopNotifications: (enabled: boolean) => updateConfig("set_desktop_notifications", { enabled }),
  testDesktopNotification: () => invoke<void>("test_desktop_notification"),
  openGithubUrl: (url: string) => (isTauri ? invoke<void>("open_github_url", { url }) : Promise.resolve(void window.open(url))),
  /** Starts a T3 Code thread for a stuck job. A local action on this Mac only. */
  sendToT3: (repo: string, title: string, brief: string) => invoke<T3Handoff>("send_to_t3", { repo, title, brief }),
  sendIssueToT3: (repo: string | null, title: string, brief: string) => invoke<T3Handoff>("send_issue_to_t3", { repo, title, brief }),
  openT3Thread: (threadUrl: string | null, projectDir: string) => invoke<void>("open_t3_thread", { threadUrl, projectDir }),

  // Desired state (inventory/fleet.toml). Checks only read; changes run from a
  // review, and only if the host still matches it.
  desiredRefresh: (host: string | null = null) => invoke<void>("desired_refresh", { host }),
  desiredDoctor: (host: string | null = null) => invoke<void>("desired_doctor", { host }),
  desiredLogs: (runner: string, lines: number) => invoke<string>("desired_logs", { runner, lines }),
  desiredReview: (request: ChangeRequest) => invoke<ReviewView>("desired_review", { request }),
  desiredExecute: (reviewId: string, secrets: ChangeSecrets, confirmation: string | null) =>
    invoke<void>("desired_execute", { reviewId, secrets, confirmation }),
  desiredDismissOperation: () => invoke<void>("desired_dismiss_operation"),

  // Local read-only API for agents
  getLocalApiStatus: (): Promise<LocalApiStatus> =>
    isTauri
      ? invoke("get_local_api_status")
      : Promise.resolve({ enabled: false, url: null, error: "Only in the desktop app", discoveryFile: null }),
  setLocalApi: (on: boolean) => updateConfig("set_local_api", { on }),

  // Updates from main, built in the checkout the app came from.
  checkAppUpdate: (): Promise<AppUpdate> => (isTauri ? invoke("check_app_update") : Promise.resolve({ state: "development" })),
  installAppUpdate: () => invoke<void>("install_app_update"),
};

/** Mirrors `AppUpdate` in src-tauri/src/app_update.rs, which has no generated binding. */
export type AppUpdate =
  | { state: "development" }
  | { state: "upToDate"; current: string }
  | { state: "available"; current: string; latest: string }
  | { state: "checkFailed"; current: string; error: string };

/** Mirrors `LocalApiStatus` in src-tauri/src/local_api.rs, which has no generated binding. */
export interface LocalApiStatus {
  enabled: boolean;
  url: string | null;
  error: string | null;
  discoveryFile: string | null;
}

export async function onFleetUpdated(handler: (view: FleetView) => void): Promise<() => void> {
  if (!isTauri) return () => {};
  const { listen } = await import("@tauri-apps/api/event");
  return listen<FleetView>("fleet-updated", (e) => handler(e.payload));
}

export async function onConfigUpdated(handler: () => void): Promise<() => void> {
  if (!isTauri) {
    previewConfigEvents.addEventListener("config-updated", handler);
    return () => previewConfigEvents.removeEventListener("config-updated", handler);
  }
  const { listen } = await import("@tauri-apps/api/event");
  return listen("config-updated", handler);
}

export async function emitEvent(name: string): Promise<void> {
  if (!isTauri) {
    if (name === "config-updated") previewConfigEvents.dispatchEvent(new Event(name));
    return;
  }
  const { emit } = await import("@tauri-apps/api/event");
  await emit(name);
}

export function errorText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  return String(e);
}
