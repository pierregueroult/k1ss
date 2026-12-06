import { describe, expect, it } from "vitest";

import { rangeSchema, rangeSeconds } from "./schemas";

describe("rangeSchema", () => {
  it("accepts a known range", () => {
    expect(rangeSchema.parse("1h")).toBe("1h");
  });

  it("rejects an unknown range", () => {
    expect(rangeSchema.safeParse("2h").success).toBe(false);
  });
});

describe("rangeSeconds", () => {
  it("maps every range to its duration in seconds", () => {
    expect(rangeSeconds["7d"]).toBe(604800);
  });
});
