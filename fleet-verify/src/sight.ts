// Proves from the model's own transcript that it received pictures and read them.
import { createHash } from "node:crypto";

/** One picture the tester tool made. The code is drawn in the picture and is never sent as text. */
export type Look = { code: string; sha256: string; kind: "screen" | "pdf"; at: string; url?: string; site?: string; file?: string; supplied?: boolean; page?: number; of?: number };
export type Seen = { code: string; seen: string };
export type Sight = {
  /** Pictures whose exact bytes are in the transcript the model was given. */
  received: Look[];
  /** Codes the tester cited that match a picture it received. */
  cited: string[];
  /** Codes the tester cited that match no picture it received. */
  invented: string[];
  /** Codes that leaked as text. A cited code only proves sight when this is empty. */
  leaked: string[];
  /** Read at least one screen and one PDF page, with no invented or leaked code. */
  proven: boolean;
};

type Block = { type?: string; text?: string; source?: { data?: string }; content?: unknown };

/** Every block a tool returned to the model, in order. */
function toolBlocks(transcript: string): Block[] {
  const blocks: Block[] = [];
  for (const line of transcript.split("\n")) {
    if (!line.trim()) continue;
    const event = JSON.parse(line) as { type?: string; message?: { content?: unknown } };
    if (event.type !== "user" || !Array.isArray(event.message?.content)) continue;
    for (const part of event.message.content as Block[]) {
      if (part.type !== "tool_result") continue;
      if (Array.isArray(part.content)) blocks.push(...(part.content as Block[]));
      else if (typeof part.content === "string") blocks.push({ type: "text", text: part.content });
    }
  }
  return blocks;
}

export function picturesIn(transcript: string): Map<string, Buffer> {
  const pictures = new Map<string, Buffer>();
  for (const block of toolBlocks(transcript)) {
    if (block.type !== "image" || !block.source?.data) continue;
    const bytes = Buffer.from(block.source.data, "base64");
    pictures.set(createHash("sha256").update(bytes).digest("hex"), bytes);
  }
  return pictures;
}

export function proveSight(transcript: string, looks: readonly Look[], citedCodes: readonly string[]): Sight {
  const pictures = picturesIn(transcript);
  const text = toolBlocks(transcript)
    .map((block) => block.text ?? "")
    .join("\n");
  const received = looks.filter((look) => pictures.has(look.sha256));
  const known = new Map(received.map((look) => [look.code, look]));
  const unique = [...new Set(citedCodes)];
  const cited = unique.filter((code) => known.has(code));
  const invented = unique.filter((code) => !known.has(code));
  const leaked = received.map((look) => look.code).filter((code) => text.includes(code));
  const kinds = new Set(cited.map((code) => known.get(code)?.kind));
  return { received, cited, invented, leaked, proven: kinds.has("screen") && kinds.has("pdf") && !invented.length && !leaked.length };
}
