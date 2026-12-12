// Bombadil spec for MachinePreferencesForm. The first step edits the description and saves. After that, Bombadil
// picks name and description edits and Save in random orders. The save action reads the fields on screen, presses
// Save and waits for the form to finish. It then checks that exactly one native request went out, that it carries
// what the screen showed, and that no request arrived since the last Save.
//
// Run it from tests/ui with the repo's packages installed (bun install --frozen-lockfile at the root):
//   bun install --frozen-lockfile && bun run check   a 15 s run, trace in target/ui/machine-preferences/trace.bin
//   bun run replay <trace>                           replays a trace against the current form
import { always, eventually } from "@antithesishq/bombadil";
import { actions, extract, registerCustomAction } from "@antithesishq/bombadil/browser";

const outcome = extract((s) => {
  const writes = s.document.querySelector("#writes");
  return {
    problem: writes?.getAttribute("data-problem") ?? null,
    editedSaves: Number(writes?.getAttribute("data-edited-saves") ?? 0),
  };
});

/** Every Save sends exactly one native request, and it carries the name and description the screen showed. */
export const saveSendsWhatTheScreenShows = always(() => outcome.current.problem === null);

/** The run is only worth something if a Save of edited values ran. */
export const anEditedSaveRan = eventually(() => outcome.current.editedSaves > 0).within(5, "seconds");

// Bombadil types the page's window as Window, which leaves out its constructors.
type View = Window & typeof globalThis;
type Field = "input" | "textarea";
interface Write {
  cmd: string;
  payload: { id: string; displayName: string; description: string };
}

async function editField(doc: Document, win: Window, field: Field, text: string) {
  const element = doc.querySelector(field);
  const next = text === "" ? "" : `${element?.value}${text}`;
  if (!element || element.disabled || next === element.value) return;
  // React tracks the value setter, so set it through the element's prototype and send the input event React reads.
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(element), "value")?.set?.call(element, next);
  element.dispatchEvent(new (win as View).Event("input", { bubbles: true }));
}

async function saveForm(doc: Document, win: Window) {
  const view = win as View;
  const writes = doc.querySelector("#writes");
  const machine = doc.querySelector("#machine");
  const input = doc.querySelector("input");
  const textarea = doc.querySelector("textarea");
  // Find Save by its role in the form, not its label. The type property includes the browser's default of submit.
  const submit = () => Array.from(doc.querySelectorAll<HTMLButtonElement>("form button")).find((b) => b.type === "submit");
  const button = submit();
  if (!(writes instanceof view.HTMLElement) || !(machine instanceof view.HTMLElement) || !input || !textarea) return;
  const problem = (text: string) => void (writes.dataset.problem ??= text);
  const shown = { displayName: input.value, description: textarea.value };
  // A successful Save mounts the next form, which changes these, so read them now.
  const machineId = machine.dataset.id;
  const edited = shown.displayName !== machine.dataset.mountedName || shown.description !== machine.dataset.mountedDescription;
  if (!button) return problem("Save was missing.");
  // A form may disable Save until something changes. That is fine. A disabled Save after an edit is not.
  if (button.disabled) return edited ? problem(`Save was disabled after an edit to ${JSON.stringify(shown)}.`) : undefined;

  // The fixture's own mock writes this list, so its shape is known.
  const sent = () => JSON.parse(writes.dataset.list ?? "[]") as Write[];
  const before = sent().length;
  // A request that arrives after a Save finished, or from an edit, is not what the screen showed when Save ran.
  const checked = Number(writes.dataset.checked ?? 0);
  if (before !== checked) return problem(`A request arrived outside a Save: ${JSON.stringify(sent().slice(checked))}.`);
  button.click();
  // Wait until the request arrived and the form is idle again, up to one second.
  const busy = () => submit()?.disabled === true;
  for (let i = 0; i < 100 && (sent().length === before || busy()); i++) {
    await new Promise((resolve) => view.setTimeout(resolve, 10));
  }

  const requests = sent().slice(before);
  const [request] = requests;
  const matches =
    requests.length === 1 &&
    request.cmd === "set_machine_preferences" &&
    request.payload.id === machineId &&
    request.payload.displayName === shown.displayName &&
    request.payload.description === shown.description;
  if (!matches) return problem(`The screen showed ${JSON.stringify(shown)}, and Save sent ${JSON.stringify(requests)}.`);
  writes.dataset.checked = String(before + 1);
  if (edited) {
    writes.dataset.editedSaves = String(Number(writes.dataset.editedSaves ?? 0) + 1);
  }
}

const edit = registerCustomAction("edit", (doc, win, field: Field, text: string) => editField(doc, win, field, text));
const save = registerCustomAction("save", saveForm);
/** Edits the description and saves, so every run has an edited Save before the random steps start. */
const editAndSave = registerCustomAction("editAndSave", async (doc, win) => {
  await editField(doc, win, "textarea", "a");
  await saveForm(doc, win);
});

// Text that a Save path is likely to mangle: plain letters, single and double spaces (trimming and collapsing),
// line breaks and tabs, non-ASCII letters, and characters HTML or JSON escape. "" clears the field.
const texts = ["a", " ", "  ", "\n", "\t", "é漢", `<&>"'\\`, ""];

/** Types the name field's placeholder, which is the machine's default name. */
const typePlaceholder = registerCustomAction("typePlaceholder", async (doc, win) => {
  const input = doc.querySelector("input");
  if (!input || input.disabled || input.value === input.placeholder) return;
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value")?.set?.call(input, input.placeholder);
  input.dispatchEvent(new (win as View).Event("input", { bubbles: true }));
});

export const steps = actions(() =>
  outcome.current.editedSaves === 0
    ? [editAndSave()]
    : [
        ...texts.map((text) => edit("input", text)),
        ...texts.map((text) => edit("textarea", text)),
        typePlaceholder(),
        save(),
        save(),
      ],
);
