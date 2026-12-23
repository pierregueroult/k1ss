import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { ProposalRows } from "./proposal-rows";

const rows = [
  {
    name: "web",
    context: ".",
    dockerfile: "apps/web/Dockerfile",
    port: 3000,
    selected: true,
    origin: "apps/web/Dockerfile",
  },
  {
    name: "worker",
    context: "apps/worker",
    dockerfile: "apps/worker/Dockerfile",
    port: 70000,
    selected: false,
    origin: "apps/worker/Dockerfile",
  },
];

describe("ProposalRows", () => {
  const html = renderToStaticMarkup(<ProposalRows id="picker" rows={rows} onChange={() => {}} />);
  const inputs = html.match(/<input[^>]*>/g) ?? [];

  it("keeps every input out of the application form", () => {
    // An input without form owner neither submits the form on Enter nor
    // takes part in its validation.
    // Four fields and the checkbox input per row.
    expect(inputs).toHaveLength(10);
    for (const input of inputs) expect(input).toContain('form=""');
  });

  it("puts no native constraint on the inputs", () => {
    for (const input of inputs) expect(input).not.toMatch(/\s(required|min|max|pattern)=/);
  });
});
