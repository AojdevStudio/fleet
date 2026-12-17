// @vitest-environment happy-dom
/**
 * The Fleet service form over the real component, with the app faked at the Tauri boundary
 * (`window.__TAURI_INTERNALS__`). Any order of edits, saves, removes and failed writes leaves the
 * form on the last setting the app confirmed, or on the draft when a write failed.
 */
import fc from "fast-check";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it } from "vitest";
import type { FleetBrokerSetting } from "../bindings/FleetBrokerSetting";

/** The app behind the boundary: it stores the address without a trailing slash, as Rust does. */
const app = { stored: null as FleetBrokerSetting | null, failNext: false };
const FAILED = "Couldn't save: the settings file is read-only.";
const ONE_BLANK = "Enter both the Fleet service address and its token file.";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
Object.assign(window, {
  __TAURI_INTERNALS__: {
    invoke: async (cmd: string, args: { address?: string; tokenFile?: string }) => {
      if (cmd === "test_broker_setting") {
        if (app.failNext) {
          app.failNext = false;
          throw FAILED;
        }
        const address = (args.address ?? "").trim().replace(/\/$/, "");
        const tokenFile = (args.tokenFile ?? "").trim();
        if (!address || !tokenFile) throw ONE_BLANK;
        return { address, environments: 2, held: 1, waiting: 0 };
      }
      if (cmd === "set_broker_setting") {
        if (app.failNext) {
          app.failNext = false;
          throw FAILED;
        }
        const address = (args.address ?? "").trim().replace(/\/$/, "");
        const tokenFile = (args.tokenFile ?? "").trim();
        if (!address !== !tokenFile) throw ONE_BLANK;
        app.stored = address ? { address, tokenFile } : null;
        return null;
      }
      if (cmd === "get_config") return { broker: app.stored };
      return null;
    },
  },
});

// After the boundary exists, so `isTauri` is true.
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { BrokerSetting } = await import("./GeneralSettings");
const { LB_TEXT } = await import("../lib/loadBalancingText");

type Step =
  | { kind: "edit"; address: string; tokenFile: string }
  | { kind: "save" }
  | { kind: "remove" }
  | { kind: "failNext" };

const text = fc.constantFrom("", "https://fleet.example.com", "https://fleet.example.com/", " https://other.example.com ", "~/token", "/tmp/fictional-token");
const step: fc.Arbitrary<Step> = fc.oneof(
  fc.record({ kind: fc.constant("edit" as const), address: text, tokenFile: text }),
  fc.constant({ kind: "save" as const }),
  fc.constant({ kind: "remove" as const }),
  fc.constant({ kind: "failNext" as const }),
);

let unmount: (() => void) | null = null;
afterEach(() => {
  unmount?.();
  unmount = null;
  document.body.innerHTML = "";
});

const input = (label: string) => {
  const found = document.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`);
  if (!found) throw new Error(`no input ${label}`);
  return found;
};
const button = (label: string) => [...document.querySelectorAll("button")].find((b) => b.textContent === label) ?? null;
const type = (field: HTMLInputElement, value: string) => {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(field, value);
  field.dispatchEvent(new Event("input", { bubbles: true }));
};
/** Lets the save, the config read and React settle. */
const settle = async () => {
  for (let i = 0; i < 10; i++) await act(async () => new Promise((r) => setTimeout(r, 0)));
};

describe("the Fleet service form", () => {
  it("follows the last confirmed setting, and keeps the draft when a write fails", async () => {
    await fc.assert(
      fc.asyncProperty(fc.option(fc.constantFrom<FleetBrokerSetting>({ address: "https://fleet.example.com", tokenFile: "~/token" }), { nil: null }), fc.array(step, { maxLength: 8 }), async (saved, steps) => {
        app.stored = saved;
        app.failNext = false;
        unmount?.();
        document.body.innerHTML = "";
        const host = document.createElement("div");
        document.body.append(host);
        const root = createRoot(host);
        const client = new QueryClient();
        await act(async () => root.render(<QueryClientProvider client={client}><BrokerSetting saved={saved} /></QueryClientProvider>));
        unmount = () => act(() => root.unmount());
        let confirmed = saved;
        for (const s of steps) {
          const draft = { address: input(LB_TEXT.settings.addressLabel).value, tokenFile: input(LB_TEXT.settings.tokenLabel).value };
          if (s.kind === "failNext") {
            app.failNext = true;
            continue;
          }
          if (s.kind === "edit") {
            await act(async () => {
              type(input(LB_TEXT.settings.addressLabel), s.address);
              type(input(LB_TEXT.settings.tokenLabel), s.tokenFile);
            });
            continue;
          }
          const target = button(s.kind === "save" ? LB_TEXT.settings.save : LB_TEXT.settings.remove);
          if (!target || target.disabled) continue;
          const sent = s.kind === "remove" ? { address: "", tokenFile: "" } : draft;
          const refusal = app.failNext ? FAILED : !sent.address.trim() !== !sent.tokenFile.trim() ? ONE_BLANK : null;
          await act(async () => target.click());
          await settle();
          if (refusal) {
            expect(app.stored, "a failed write changed the setting").toEqual(confirmed);
            expect({ address: input(LB_TEXT.settings.addressLabel).value, tokenFile: input(LB_TEXT.settings.tokenLabel).value }, "the draft").toEqual(draft);
            expect(document.body.textContent).toContain(refusal);
          } else {
            confirmed = app.stored;
            expect(input(LB_TEXT.settings.addressLabel).value).toBe(confirmed?.address ?? "");
            expect(input(LB_TEXT.settings.tokenLabel).value).toBe(confirmed?.tokenFile ?? "");
            expect(button(LB_TEXT.settings.save)?.disabled, "Save after a confirmed write").toBe(true);
          }
          expect(button(LB_TEXT.settings.remove) !== null, "Remove shows only with a setting").toBe(confirmed !== null);
        }
      }),
      {
        numRuns: 200,
        examples: [
          // The app drops the trailing slash. The form must show what it stored.
          [{ address: "https://fleet.example.com", tokenFile: "~/token" }, [{ kind: "edit", address: "https://fleet.example.com/", tokenFile: "~/token" }, { kind: "save" }]],
          // A failed remove keeps the draft and the saved setting.
          [{ address: "https://fleet.example.com", tokenFile: "~/token" }, [{ kind: "edit", address: "https://other.example.com", tokenFile: "/tmp/fictional-token" }, { kind: "failNext" }, { kind: "remove" }]],
        ],
      },
    );
    // 200 renders take about 3 s. The default 5 s limit would fail a loaded machine.
  }, 30_000);
});
