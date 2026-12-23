import { describe, expect, it } from "vitest";

import { proposalSchema } from "./schemas";

describe("proposalSchema", () => {
  const proposal = { name: "web", context: ".", dockerfile: "apps/web/Dockerfile", port: 3000 };

  it("reads a proposal with or without a port", () => {
    expect(proposalSchema.parse(proposal)).toEqual(proposal);
    expect(proposalSchema.parse({ ...proposal, port: null }).port).toBeNull();
  });

  it("rejects a port out of range", () => {
    expect(proposalSchema.safeParse({ ...proposal, port: 0 }).success).toBe(false);
  });
});
