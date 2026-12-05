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
    const html = render({ kind: "sent", threadId: "thread-42" });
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

  it("offers no retry when T3 Code may have started a thread", () => {
    const html = render({ kind: "unconfirmed", message: "T3 Code may have started a thread. Check T3 Code before you send this job again.", brief: "the brief" });
    expect(html).toContain("Check T3 Code before you send this job again.");
    expect(html).toContain("Copy brief");
    expect(html).not.toContain("Try again");
    expect(html).not.toContain("Send to T3</button>");
  });
});
