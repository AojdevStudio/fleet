import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { T3SendControl } from "./SendToT3";

const render = (state: Parameters<typeof T3SendControl>[0]["state"]) => renderToStaticMarkup(<T3SendControl state={state} onSend={() => {}} />);

describe("Send to T3", () => {
  it("can't be pressed again while a send is in flight", () => {
    expect(render(undefined)).toMatch(/<button[^>]*>Send to T3<\/button>/);
    expect(render({ kind: "sending" })).toMatch(/<button[^>]*disabled=""[^>]*>Sending…<\/button>/);
  });

  it("shows the thread id once sent, with no button", () => {
    const html = render({ kind: "sent", thread: { threadId: "thread-42", projectDir: "/p" } });
    expect(html).toContain("Sent to T3.");
    expect(html).toContain("thread-42");
    expect(html).not.toContain("Send to T3</button>");
  });

  it("shows the error sentence with a retry and a way to copy the brief", () => {
    const html = render({ kind: "failed", message: "No checkout of acme-demo/web was found in /p.", brief: "the brief" });
    expect(html).toContain('role="alert"');
    expect(html).toContain("No checkout of acme-demo/web was found in /p.");
    expect(html).toContain("Try again");
    expect(html).toContain("Copy brief");
  });
});
