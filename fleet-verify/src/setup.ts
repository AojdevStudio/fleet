// One-time setup: a person signed in to GitHub presses one button, and the App's credentials go
// straight into the secret store. Nothing secret is printed or written to disk.
import { execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdirSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { loadConfig } from "./config";

const config = loadConfig();
const state = randomBytes(16).toString("hex");
const manifest = {
  name: "Fleet Verify",
  url: "https://github.com/AojdevStudio/fleet",
  hook_attributes: { url: config.webhookUrl, active: true },
  redirect_url: `${config.setupUrl}/created`,
  public: false,
  default_permissions: { checks: "write", contents: "read", issues: "read", pull_requests: "read", metadata: "read" },
  default_events: ["issue_comment"],
};
const attr = (text: string) => text.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;");
const store = (key: string, value: string) =>
  execFileSync("hush", ["add", "--key", key, "--project", "API Keys", "--note", "Fleet Verify GitHub App"], {
    input: value,
    stdio: ["pipe", "ignore", "inherit"],
  });

type App = { id: number; slug: string; html_url: string; pem: string; webhook_secret: string };
// GitHub gives the credentials once. They stay in memory, so reloading the page retries a failed save.
let app: App | undefined;
const stored = new Set<string>();

createServer(async (request, response) => {
  const url = new URL(request.url ?? "/", config.setupUrl);
  const page = (status: number, body: string) =>
    response
      .writeHead(status, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" })
      .end(`<!doctype html><meta name=viewport content="width=device-width"><title>Fleet Verify setup</title><body style="font:18px system-ui;max-width:36rem;margin:3rem auto;padding:0 1rem">${body}`);
  try {
    if (url.pathname === "/")
      return page(
        200,
        `<h1>Fleet Verify setup</h1><p>This creates a private GitHub App in ${attr(config.org)}. It can read code, issues and pull requests, and write checks.</p><form method="post" action="https://github.com/organizations/${encodeURIComponent(config.org)}/settings/apps/new?state=${state}"><input type="hidden" name="manifest" value="${attr(JSON.stringify(manifest))}"><button style="font:inherit;padding:.6rem 1rem">Continue to GitHub</button></form>`,
      );
    if (url.pathname === "/created" && url.searchParams.get("state") === state) {
      if (!app) {
        const code = url.searchParams.get("code") ?? "";
        const reply = await fetch(`https://api.github.com/app-manifests/${encodeURIComponent(code)}/conversions`, { method: "POST" });
        if (!reply.ok) return page(502, `<p>GitHub did not accept the code (${reply.status}). Start again.</p>`);
        app = (await reply.json()) as App;
      }
      for (const [name, value] of [["FLEET_VERIFY_APP_KEY", app.pem], ["FLEET_VERIFY_WEBHOOK_SECRET", app.webhook_secret]] as const) {
        if (!stored.has(name)) store(name, value);
        stored.add(name);
      }
      mkdirSync(config.stateDir, { recursive: true });
      writeFileSync(`${config.stateDir}/app.json`, JSON.stringify({ id: app.id, slug: app.slug, url: app.html_url }));
      console.log(`created app ${app.slug} (${app.id})`);
      const repos = Object.keys(config.targets).map(attr).join(", ");
      return page(
        200,
        `<h1>App created</h1><p>Last step: install it on <b>only</b> ${repos}.</p><p><a href="${attr(app.html_url)}/installations/new">Install the App</a>, choose <b>Only select repositories</b>, pick ${repos}, then press Install.</p>`,
      );
    }
    return page(404, "<p>Not found.</p>");
  } catch (error) {
    console.error("setup failed", error instanceof Error ? error.name : "");
    return page(500, "<p>Setup failed. Reload this page to try again.</p>");
  }
}).listen(config.port + 1, "127.0.0.1", () => console.log("setup page is ready"));
