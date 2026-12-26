import type { FleetView } from "../bindings/FleetView";
import type { QueuedJobView } from "../bindings/QueuedJobView";

/** Where a job waits in its runner-up pool. Null for a job that waits for a registered runner. */
export function poolWait(view: FleetView, q: QueuedJobView): string | null {
  if (!q.pool) return null;
  const pool = view.pools?.pools.find((p) => p.name === q.pool);
  return pool ? `In ${q.pool}, ${pool.free} of ${pool.places} places free` : `In ${q.pool}`;
}
