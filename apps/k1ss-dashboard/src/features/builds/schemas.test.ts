import { describe, expect, it } from "vitest";

import { buildSettingsSchema } from "./schemas";

describe("buildSettingsSchema", () => {
  const settings = { maxSourceMib: 1024, timeoutMinutes: 30, concurrency: 2 };

  it("accepts the defaults", () => {
    expect(buildSettingsSchema.parse(settings)).toEqual(settings);
  });

  it("uses the controller bounds and messages", () => {
    expect(
      buildSettingsSchema.safeParse({ ...settings, maxSourceMib: 15 }).error?.issues[0]?.message,
    ).toBe("The source archive limit must be between 16 and 8192 MiB");
    expect(buildSettingsSchema.safeParse({ ...settings, timeoutMinutes: 241 }).success).toBe(false);
    expect(buildSettingsSchema.safeParse({ ...settings, concurrency: 9 }).success).toBe(false);
    expect(buildSettingsSchema.safeParse({ ...settings, concurrency: 1.5 }).success).toBe(false);
  });
});
