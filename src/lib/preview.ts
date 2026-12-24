import type { FleetChecks } from "../bindings/FleetChecks";
import type { FleetProjects } from "../bindings/FleetProjects";
import checks from "../fixtures/demo-checks.json";
import projects from "../fixtures/demo-projects.json";
import type { FleetView } from "../bindings/FleetView";
import fixture from "../fixtures/demo-fleet.json";

const ISO = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?(Z|[+-]\d{2}:\d{2})$/;

/** Moves every timestamp in `value` by `deltaMs`, so a fixed fixture looks current. */
function shiftTimestamps<T>(value: T, deltaMs: number): T {
  if (typeof value === "string") {
    return (ISO.test(value) ? new Date(Date.parse(value) + deltaMs).toISOString() : value) as T;
  }
  if (Array.isArray(value)) return value.map((v) => shiftTimestamps(v, deltaMs)) as T;
  if (value && typeof value === "object") {
    return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, shiftTimestamps(v, deltaMs)])) as T;
  }
  return value;
}

/** Browser-only preview of the Projects page. `?projects=notSetUp` in the URL shows that state. */
export function previewProjects(): FleetProjects {
  const asked = typeof location === "undefined" ? null : new URLSearchParams(location.search).get("projects");
  if (asked === "notSetUp") return { state: "notSetUp", path: "/Users/you/fleet/inventory/projects.toml" };
  return { ...(projects as FleetProjects), readAt: new Date().toISOString() } as FleetProjects;
}

/** Browser-only preview of the saved answer. `?checks=missing` or `?checks=failed` in the URL shows that state. */
export async function previewChecks(): Promise<FleetChecks> {
  const asked = typeof location === "undefined" ? null : new URLSearchParams(location.search).get("checks");
  const path = "/Users/you/fleet/inventory/fleet-read.json";
  if (asked === "missing") return { state: "missing", path };
  if (asked === "failed") throw new Error(`${path} can't be used: it isn't a complete fleet-read-answer/v1 answer (line 1).`);
  return shiftTimestamps(checks as FleetChecks, Date.now() - Date.parse(fixture.generatedAt));
}

/** Browser-only preview: the demo fixture with timestamps moved to now. */
export function previewFleet(): FleetView {
  const view = fixture as unknown as FleetView;
  const deltaMs = Date.now() - Date.parse(view.generatedAt);
  const shifted = shiftTimestamps(view, deltaMs);
  const { broker } = shifted;
  if (broker.state !== "current") return shifted;
  // The broker's clock is in Unix milliseconds, which the pass above leaves alone.
  const { board } = broker.read;
  const requests = board.requests.map((r) => ({ ...r, decidedMs: r.decidedMs + deltaMs }));
  const read = { ...broker.read, board: { ...board, nowMs: board.nowMs + deltaMs, requests } };
  // `?broker=notConfigured` or `?broker=failed` in the preview's URL shows that state, so a check can drive it.
  switch (typeof location === "undefined" ? null : new URLSearchParams(location.search).get("broker")) {
    case "notConfigured":
      return { ...shifted, broker: { state: "notConfigured" } };
    case "failed":
      return { ...shifted, broker: { state: "failed", address: broker.address, error: "The Fleet service answered HTTP 503.", failedAt: new Date().toISOString(), last: read } };
    default:
      return { ...shifted, broker: { ...broker, read } };
  }
}
