import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
describe("inventory that fails to load", () => {
  it("says why, with the error and the path, on the first screen with and without an organization", async () => {
    const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
    const { previewFleet } = await import("../../lib/preview");
    const { Overview } = await import("./Overview");
    const failed = previewFleet();
    failed.source = "live";
    failed.machines = [];
    failed.plan = { ...failed.plan, inventoryError: "No such file or directory", inventoryPath: "/fake/fleet.toml" };
    for (const view of [failed, { ...failed, orgs: [] }]) {
      const html = renderToStaticMarkup(
        <QueryClientProvider client={new QueryClient()}><Overview view={view} /></QueryClientProvider>,
      );
      expect(html).toContain("The inventory couldn&#x27;t be loaded");
      expect(html).toContain("No such file");
      expect(html).toContain("/fake/fleet.toml");
    }
  });
});

describe("source health line", () => {
  it("shows every source, and a failing one with its error and last good read", async () => {
    const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
    const { previewFleet } = await import("../../lib/preview");
    const { Overview } = await import("./Overview");
    const view = previewFleet();
    const org = view.orgs[0]!;
    const late = "GitHub's job scan for acme-demo didn't finish within 90 seconds.";
    view.orgs = [{ ...org, error: late, jobsError: late, runnersError: null }];
    const html = renderToStaticMarkup(
      <QueryClientProvider client={new QueryClient()}><Overview view={view} /></QueryClientProvider>,
    );
    expect(html).toContain(`GitHub ${org.login} jobs failing, last good `);
    expect(html).toMatch(new RegExp(`>GitHub ${org.login} runners (just now|\\d+\\w ago)<`));
    expect(html).toContain("didn&#x27;t finish within 90 seconds");
    expect(html).toMatch(/>Tailscale (just now|\d+\w ago)</);
    expect(html).toMatch(/>Pools (just now|\d+\w ago)</);
  });
});

describe("source health line for an account that scans no jobs", () => {
  it("shows its runner read and no job read", async () => {
    const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
    const { previewFleet } = await import("../../lib/preview");
    const { Overview } = await import("./Overview");
    const view = previewFleet();
    const org = view.orgs[0]!;
    view.orgs = [{ ...org, repoScope: { kind: "none" } }];
    const html = renderToStaticMarkup(
      <QueryClientProvider client={new QueryClient()}><Overview view={view} /></QueryClientProvider>,
    );
    expect(html).toContain(`GitHub ${org.login} runners`);
    expect(html).not.toContain(`GitHub ${org.login} jobs`);
  });
});
