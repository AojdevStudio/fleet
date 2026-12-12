import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { previewFleet } from "./lib/preview";
import { EventTimeline } from "./components/details/Monitoring";

const css = readFileSync(new URL("./styles.css", import.meta.url), "utf8");

/** Where each dark-mode `@media` block starts and ends, by matching braces. */
const darkRanges = [...css.matchAll(/@media \(prefers-color-scheme: dark\)\s*\{/g)].map((m): [number, number] => {
  let depth = 1;
  let i = m.index + m[0].length;
  for (; depth > 0; i++) depth += css[i] === "{" ? 1 : css[i] === "}" ? -1 : 0;
  return [m.index, i];
});

/** The custom properties a block declares, such as `:root { … }` or `html.glass { … }`, in light or dark mode. */
function block(selector: string, dark: boolean): Record<string, string> {
  const tokens: Record<string, string> = {};
  for (const m of css.matchAll(/([:.\w-]+)\s*\{([^{}]*)\}/g)) {
    const inDark = darkRanges.some(([a, b]) => m.index > a && m.index < b);
    if (m[1] !== selector || inDark !== dark) continue;
    for (const d of m[2].matchAll(/(--[\w-]+):\s*([^;]+);/g)) tokens[d[1]] = d[2].trim();
  }
  return tokens;
}

/** The main window's tokens: `:root`, then `html.glass`, each with its dark-mode block. */
function tokens(dark: boolean) {
  return {
    ...block(":root", false),
    ...(dark ? block(":root", true) : {}),
    ...block("html.glass", false),
    ...(dark ? block("html.glass", true) : {}),
  };
}

type Rgba = [number, number, number, number];

function oklchToRgb(l: number, c: number, h: number): [number, number, number] {
  const a = c * Math.cos((h * Math.PI) / 180);
  const b = c * Math.sin((h * Math.PI) / 180);
  const l_ = (l + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m_ = (l - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s_ = (l - 0.0894841775 * a - 1.291485548 * b) ** 3;
  const lin = [
    4.0767416621 * l_ - 3.3077115913 * m_ + 0.2309699292 * s_,
    -1.2684380046 * l_ + 2.6097574011 * m_ - 0.3413193965 * s_,
    -0.0041960863 * l_ - 0.7034186147 * m_ + 1.707614701 * s_,
  ];
  return lin.map((v) => {
    const x = Math.min(1, Math.max(0, v));
    return 255 * (x <= 0.0031308 ? 12.92 * x : 1.055 * x ** (1 / 2.4) - 0.055);
  }) as [number, number, number];
}

function parseColor(value: string, all: Record<string, string>): Rgba {
  const v = value.trim();
  const ref = /^var\((--[\w-]+)\)$/.exec(v);
  if (ref) return parseColor(all[ref[1]], all);
  if (v.startsWith("#")) {
    const n = Number.parseInt(v.slice(1), 16);
    return [(n >> 16) & 255, (n >> 8) & 255, n & 255, 1];
  }
  const nums = (v.match(/[\d.]+/g) ?? []).map(Number);
  if (v.startsWith("oklch")) return [...oklchToRgb(nums[0], nums[1], nums[2]), nums[3] ?? 1];
  if (v.startsWith("rgb")) return [nums[0], nums[1], nums[2], nums[3] ?? 1];
  throw new Error(`Unknown color: ${v}`);
}

function over(top: Rgba, under: Rgba): Rgba {
  const a = top[3];
  return [0, 1, 2].map((i) => top[i] * a + under[i] * (1 - a)).concat(1) as Rgba;
}

function luminance([r, g, b]: Rgba): number {
  const [R, G, B] = [r, g, b].map((v) => {
    const x = v / 255;
    return x <= 0.04045 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * R + 0.7152 * G + 0.0722 * B;
}

function contrast(a: Rgba, b: Rgba): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

describe("Event history timestamps", () => {
  it("read at WCAG AA (4.5:1) over their card, in light and dark mode", () => {
    const view = previewFleet();
    const html = renderToStaticMarkup(
      <QueryClientProvider client={new QueryClient()}><EventTimeline view={view} latest={view.monitoring.events} /></QueryClientProvider>,
    );
    const ink = /<time[^>]*class="[^"]*\btext-ink(-\d)?\b/.exec(html);
    expect(ink, "an event timestamp renders").not.toBeNull();
    const token = `--text${ink![1] ?? ""}`;
    for (const dark of [false, true]) {
      const t = tokens(dark);
      // The card is frosted over the window, which sits on the backdrop.
      const surface = over(parseColor(t["--card"], t), over(parseColor(t["--bg"], t), parseColor(t["--backdrop"], t)));
      const ratio = contrast(over(parseColor(t[token], t), surface), surface);
      expect(ratio, `${dark ? "dark" : "light"} mode: ${token} at ${ratio.toFixed(2)}:1`).toBeGreaterThanOrEqual(4.5);
    }
  });
});
