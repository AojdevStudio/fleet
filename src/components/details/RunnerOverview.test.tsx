import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
describe("inventory that fails to load", () => {
  it("says why, with the error and the path, on the first screen with and without an organization", async () => {
    const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
    const { previewFleet } = await import("../../lib/preview");
    const { RunnerOverview } = await import("./RunnerOverview");
    const failed = previewFleet();
    failed.source = "live";
    failed.machines = [];
    failed.plan = { ...failed.plan, inventoryError: "No such file or directory", inventoryPath: "/fake/fleet.toml" };
    for (const view of [failed, { ...failed, orgs: [] }]) {
      const html = renderToStaticMarkup(
        <QueryClientProvider client={new QueryClient()}><RunnerOverview view={view} /></QueryClientProvider>,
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
    const { RunnerOverview } = await import("./RunnerOverview");
    const view = previewFleet();
    const org = view.orgs[0]!;
    const late = "GitHub's job scan for acme-demo didn't finish within 90 seconds.";
    view.orgs = [{ ...org, error: late, jobsError: late, runnersError: null }];
    const html = renderToStaticMarkup(
      <QueryClientProvider client={new QueryClient()}><RunnerOverview view={view} /></QueryClientProvider>,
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
    const { RunnerOverview } = await import("./RunnerOverview");
    const view = previewFleet();
    const org = view.orgs[0]!;
    view.orgs = [{ ...org, repoScope: { kind: "none" } }];
    const html = renderToStaticMarkup(
      <QueryClientProvider client={new QueryClient()}><RunnerOverview view={view} /></QueryClientProvider>,
    );
    expect(html).toContain(`GitHub ${org.login} runners`);
    expect(html).not.toContain(`GitHub ${org.login} jobs`);
  });
});

describe("hosts by kind", () => {
  it("gives each kind with hosts its own table, with the pools right after the runner VMs", async () => {
    const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
    const { previewFleet } = await import("../../lib/preview");
    const { RunnerOverview } = await import("./RunnerOverview");
    const render = (view: ReturnType<typeof previewFleet>) =>
      renderToStaticMarkup(<QueryClientProvider client={new QueryClient()}><RunnerOverview view={view} /></QueryClientProvider>);
    const section = (title: string) => new RegExp(`<section data-section="${title}"`);

    const view = previewFleet();
    const html = render(view);
    expect(html).toContain("6 machines, 1 node, 1 VPS, 1 storage, 1 runner VM, 11 CI runners · acme-demo");
    const order = ["Machines", "Nodes", "VPS", "Storage", "Runner VMs", "Central pools"].map((t) => html.search(section(t)));
    expect(order.every((i) => i >= 0)).toBe(true);
    expect(order).toEqual([...order].sort((a, b) => a - b));
    for (const heading of [">Machine<", ">Node<", ">VPS<", ">Storage<", ">Runner VM<"]) expect(html).toContain(heading);
    // The legend shows once, on the first table.
    expect(html.match(/>Working</g)).toHaveLength(1);

    // A fleet of machines only shows no other kind's table.
    const machinesOnly = { ...view, machines: view.machines.filter((m) => m.kind === "machine") };
    machinesOnly.summary = { ...view.summary, machines: 6, hostsByKind: { machine: 6, node: 0, vps: 0, storage: 0, runner: 0 } };
    const plain = render(machinesOnly);
    expect(plain).toContain("6 machines, 11 runners · acme-demo");
    for (const title of ["Nodes", "VPS", "Storage", "Runner VMs"]) expect(plain).not.toMatch(section(title));
    expect(plain).toMatch(section("Machines"));
  });
});
