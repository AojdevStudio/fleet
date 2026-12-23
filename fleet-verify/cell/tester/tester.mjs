// The tester's hands and eyes, as a small MCP server over stdio. It runs inside the Cell and holds no credential.
// usage: node tester.mjs <session-dir> <name=origin>...
//
// Every picture carries a random code drawn above the image. The code is never sent as text, so a
// tester that cites it has read the pixels. looks.jsonl keeps the codes for the host to check.
import { execFileSync } from "node:child_process";
import { createHash, randomInt } from "node:crypto";
import { appendFileSync, existsSync, mkdirSync, readdirSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import { createInterface } from "node:readline";
import { chromium } from "playwright-core";

const [dir, ...siteArgs] = process.argv.slice(2);
const sites = Object.fromEntries(siteArgs.map((site) => site.split(/=(.*)/s).slice(0, 2)));
const files = join(dir, "files");
mkdirSync(files, { recursive: true });
// Files the host put here before the tester started. An app can choose a download's name, but not join this list.
const supplied = new Set(readdirSync(files));
const cameFrom = new Map();
const siteOf = (url) => Object.keys(sites).find((name) => new URL(sites[name]).origin === new URL(url).origin);

const browser = await chromium.launch({ executablePath: "/usr/bin/google-chrome-stable", chromiumSandbox: true });
const size = { width: 1280, height: 900 };
const context = await browser.newContext({ viewport: size, acceptDownloads: true, serviceWorkers: "block", recordVideo: { dir: join(dir, "video"), size } });
const allowed = new Set(Object.values(sites).map((site) => new URL(site).origin));
await context.route("**/*", (route) => {
  const { protocol, origin } = new URL(route.request().url());
  return protocol === "data:" || protocol === "blob:" || allowed.has(origin) ? route.continue() : route.abort();
});
let page = await context.newPage();
const watch = (opened) => {
  page = opened;
  opened.setDefaultTimeout(10_000);
  opened.on("dialog", (dialog) => dialog.accept());
  opened.on("download", async (download) => {
    let name = basename(download.suggestedFilename());
    // cameFrom reserves the name at once, so two downloads that overlap never share a file.
    for (let n = 2; cameFrom.has(name) || existsSync(join(files, name)); n += 1) name = `${n}-${basename(download.suggestedFilename())}`;
    cameFrom.set(name, siteOf(download.url())); // not the page: a page can start a download from another site
    await download.saveAs(join(files, name));
  });
};
watch(page);
context.on("page", watch);
// Pictures are stamped in a separate context, so the recording shows only the app.
const stamper = await (await browser.newContext({ viewport: { width: 1400, height: 1000 } })).newPage();

async function picture(png, about) {
  const letters = "ACDEFHJKMNPRTUVWXY34679";
  const code = Array.from({ length: 5 }, () => letters[randomInt(letters.length)]).join("");
  await stamper.setContent(
    `<body style="margin:0;background:#fff"><div id=all style="display:inline-block"><div style="background:#111;color:#fff;font:bold 26px monospace;padding:6px 10px">Picture code ${code}</div><img style="display:block" src="data:image/png;base64,${png.toString("base64")}"></div>`,
  );
  await stamper.waitForFunction(() => document.images[0]?.complete);
  const stamped = await stamper.locator("#all").screenshot();
  appendFileSync(
    join(dir, "looks.jsonl"),
    `${JSON.stringify({ code, sha256: createHash("sha256").update(stamped).digest("hex"), ...about, at: new Date().toISOString() })}\n`,
  );
  return stamped;
}

const text = (value) => [{ type: "text", text: value }];
const snapshot = async () => {
  await page.waitForTimeout(400);
  return `Page: ${page.url()}\n${await page.locator("body").ariaSnapshot({ mode: "ai" })}`;
};
const at = (ref) => page.locator(`aria-ref=${ref}`);
const local = (name) => {
  const path = join(files, basename(name));
  if (!existsSync(path)) throw new Error("No such file. Use files to list them.");
  return path;
};
const s = { type: "string" };
const n = { type: "number" };
const tools = {
  open: ["Open a page by address.", { url: s }, async ({ url }) => (await page.goto(url), text(await snapshot()))],
  read_page: ["Read the page's text and controls. Each control has a ref.", {}, async () => text(await snapshot())],
  click: ["Click a control.", { ref: s }, async ({ ref }) => (await at(ref).click(), text(await snapshot()))],
  type: ["Replace the text in a box.", { ref: s, text: s }, async (a) => (await at(a.ref).fill(a.text), text("Typed."))],
  choose: ["Choose an option in a list by its label.", { ref: s, option: s }, async (a) => (await at(a.ref).selectOption(a.option), text("Chosen."))],
  press: ["Press a key, for example Tab or Enter.", { key: s }, async ({ key }) => (await page.keyboard.press(key), text("Pressed."))],
  scroll: ["Scroll the page. Positive is down. One screen is about 800.", { pixels: n }, async ({ pixels }) => (await page.mouse.move(400, 450), await page.mouse.wheel(0, pixels), text("Scrolled."))],
  wait: ["Wait up to 20 seconds, then read the page.", { seconds: n }, async ({ seconds }) => (await page.waitForTimeout(Math.min(20, seconds) * 1000), text(await snapshot()))],
  look: [
    "See the screen as a picture. A code is drawn above the picture.",
    {},
    async () => {
      const shown = page;
      const url = shown.url();
      const png = await shown.screenshot();
      if (page !== shown || shown.url() !== url) throw new Error("The page changed while the picture was taken. Look again.");
      return [{ type: "image", mimeType: "image/png", data: (await picture(png, { kind: "screen", url, site: siteOf(url) })).toString("base64") }];
    },
  ],
  files: [
    "List the files you downloaded.",
    {},
    async () => text(readdirSync(files).map((name) => (name.endsWith(".pdf") ? `${name} (${pages(name)} pages)` : name)).join("\n") || "No files."),
  ],
  look_at_pdf: [
    "See one page of a downloaded PDF as a picture. A code is drawn above the picture.",
    { file: s, page: n },
    async (a) => {
      if (!(Number.isInteger(a.page) && a.page >= 1 && a.page <= pages(a.file))) throw new Error("No such page.");
      const png = execFileSync("pdftoppm", ["-r", "120", "-f", String(a.page), "-l", String(a.page), "-png", local(a.file)], { maxBuffer: 5e7 });
      return [{ type: "image", mimeType: "image/png", data: (await picture(png, { kind: "pdf", file: basename(a.file), page: a.page, of: pages(a.file), supplied: supplied.has(basename(a.file)), site: cameFrom.get(basename(a.file)) })).toString("base64") }];
    },
  ],
};
function pages(name) {
  return Number(/^Pages:\s+(\d+)/m.exec(execFileSync("pdfinfo", [local(name)]).toString())?.[1] ?? 0);
}

async function close() {
  await context.close();
  await browser.close();
  writeFileSync(join(dir, "closed"), new Date().toISOString());
  process.exit(0);
}
const send = (id, result) => process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", id, ...result })}\n`);
async function answer({ id, method, params }) {
  if (id === undefined) return;
  if (method === "initialize")
    return send(id, { result: { protocolVersion: params.protocolVersion, capabilities: { tools: {} }, serverInfo: { name: "tester", version: "1" } } });
  if (method === "tools/list")
    return send(id, {
      result: {
        tools: Object.entries(tools).map(([name, [description, properties]]) => ({
          name,
          description,
          inputSchema: { type: "object", properties, required: Object.keys(properties), additionalProperties: false },
        })),
      },
    });
  if (method !== "tools/call") return send(id, { error: { code: -32601, message: "Unknown method" } });
  try {
    const tool = Object.hasOwn(tools, params.name) ? tools[params.name] : undefined;
    if (!tool) throw new Error("Unknown tool.");
    send(id, { result: { content: await tool[2](params.arguments ?? {}) } });
  } catch (error) {
    send(id, { result: { isError: true, content: text(String(error.message).split("\n").slice(0, 6).join("\n")) } });
  }
}
// One call at a time: the tools share one page.
let turn = Promise.resolve();
createInterface({ input: process.stdin })
  .on("line", (line) => {
    if (line.trim()) turn = turn.then(() => answer(JSON.parse(line)));
  })
  .on("close", () => turn.finally(close));
for (const signal of ["SIGTERM", "SIGHUP", "SIGINT"]) process.on(signal, () => turn.finally(close));
