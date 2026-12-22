import { describe, expect, it } from "vitest";

import { LOG_PAGE_BYTES, LOG_POLL_MS, appendLog, nextLogRequest } from "./log-paging";

describe("nextLogRequest", () => {
  it("stops polling once the log is complete", () => {
    expect(nextLogRequest(0, { text: "done\n", nextOffset: 5, complete: true })).toBeNull();
  });

  it("polls again after 2 s from the next offset while the build runs", () => {
    expect(nextLogRequest(0, { text: "step 1\n", nextOffset: 7, complete: false })).toEqual({
      offset: 7,
      delay: LOG_POLL_MS,
    });
  });

  it("reads the next page at once after a full page", () => {
    expect(
      nextLogRequest(10, { text: "x", nextOffset: 10 + LOG_PAGE_BYTES, complete: false }),
    ).toEqual({ offset: 10 + LOG_PAGE_BYTES, delay: 0 });
  });
});

describe("appendLog", () => {
  it("appends text under the limit", () => {
    expect(appendLog({ text: "a", trimmed: false }, "b", 10)).toEqual({
      text: "ab",
      trimmed: false,
    });
  });

  it("keeps only the end of the log beyond the limit", () => {
    expect(appendLog({ text: "abcdef", trimmed: false }, "ghij", 6)).toEqual({
      text: "efghij",
      trimmed: true,
    });
  });
});
