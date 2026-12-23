import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { NodeVersion } from "./node-version";

const render = (node: Parameters<typeof NodeVersion>[0]["node"]) =>
  renderToStaticMarkup(<NodeVersion node={node} controllerVersion="0.1.0" />);

describe("NodeVersion", () => {
  it("shows the version and architecture without a badge when they match", () => {
    const html = render({
      version: "0.1.0",
      architecture: "x86_64",
      updateState: { state: "upToDate" },
      revoked: false,
    });
    expect(html).toContain("0.1.0");
    expect(html).toContain("x86_64");
    expect(html).not.toContain('data-slot="badge"');
  });

  it("shows the gap and its reason when no release is available", () => {
    const html = render({
      version: "0.2.0",
      architecture: "aarch64",
      updateState: { state: "noRelease", reason: "no release of 0.1.0 is available" },
      revoked: false,
    });
    expect(html).toContain('data-variant="destructive"');
    expect(html).toContain("Controller runs 0.1.0");
    expect(html).toContain("no release of 0.1.0 is available");
  });

  it("shows the reason of a failed update", () => {
    const html = render({
      version: "0.0.9",
      architecture: "x86_64",
      updateState: { state: "failed", reason: "the checksum did not match" },
      revoked: false,
    });
    expect(html).toContain("the checksum did not match");
  });

  it("shows a gap without a reason while it is not known", () => {
    const html = render({
      version: "0.0.9",
      architecture: "x86_64",
      updateState: null,
      revoked: false,
    });
    expect(html).toContain("Controller runs 0.1.0");
  });

  it("shows an update in progress", () => {
    const html = render({
      version: "0.0.9",
      architecture: "x86_64",
      updateState: { state: "updating" },
      revoked: false,
    });
    expect(html).toContain("Updating to 0.1.0");
    expect(html).not.toContain('data-variant="destructive"');
  });

  it("shows no gap badge for a revoked machine", () => {
    const html = render({
      version: "0.0.9",
      architecture: "x86_64",
      updateState: { state: "noRelease", reason: "no release of 0.1.0 is available" },
      revoked: true,
    });
    expect(html).toContain("0.0.9");
    expect(html).not.toContain('data-slot="badge"');
    expect(html).not.toContain("no release of 0.1.0 is available");
  });

  it("marks a machine that never reported its version", () => {
    const html = render({ version: null, architecture: null, updateState: null, revoked: false });
    expect(html).toContain("Unknown");
    expect(html).not.toContain('data-slot="badge"');
  });
});
