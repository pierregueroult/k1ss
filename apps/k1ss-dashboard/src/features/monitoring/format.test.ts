import { describe, expect, it } from "vitest";

import { formatBytes, formatDuration, formatNumber, percent } from "./format";

describe("formatNumber", () => {
  it("formats integers without decimals", () => {
    expect(formatNumber(2)).toBe("2");
  });
});

describe("formatBytes", () => {
  it("formats zero", () => {
    expect(formatBytes(0)).toBe("0 B");
  });

  it("formats bytes below 1 KiB", () => {
    expect(formatBytes(512)).toBe("512 B");
  });

  it("formats kibibytes", () => {
    expect(formatBytes(2048)).toBe("2 KiB");
  });

  it("formats mebibytes", () => {
    expect(formatBytes(5 * 1024 ** 2)).toBe("5 MiB");
  });
});

describe("formatDuration", () => {
  it("formats seconds", () => {
    expect(formatDuration(45)).toBe("45s");
  });

  it("formats minutes", () => {
    expect(formatDuration(300)).toBe("5m");
  });

  it("formats hours and minutes", () => {
    expect(formatDuration(7500)).toBe("2h 5m");
  });

  it("formats days and hours", () => {
    expect(formatDuration(90000)).toBe("1d 1h");
  });
});

describe("percent", () => {
  it("computes a percentage", () => {
    expect(percent(1, 4)).toBe(25);
  });

  it("returns null when the total is zero", () => {
    expect(percent(1, 0)).toBeNull();
  });
});
