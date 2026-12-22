import { describe, expect, it } from "vitest";

import { ApiError } from "../auth/api";
import {
  LOG_PAGE_BYTES,
  LOG_POLL_MS,
  appendLog,
  nextLogRequest,
  retriesLogRead,
} from "./log-paging";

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

describe("retriesLogRead", () => {
  it("retries after a lost connection", () => {
    expect(retriesLogRead(new TypeError("Failed to fetch"))).toBe(true);
  });

  it("retries while the log is unavailable or the controller fails", () => {
    for (const status of [409, 500, 502, 503]) {
      expect(retriesLogRead(new ApiError(status, "The build log is unavailable"))).toBe(true);
    }
  });

  it("stops when the server refuses or the build is gone", () => {
    for (const status of [400, 401, 403, 404]) {
      expect(retriesLogRead(new ApiError(status, "Refused"))).toBe(false);
    }
  });

  it("stops on an unexpected response", () => {
    expect(retriesLogRead(new Error("The server returned an unexpected response."))).toBe(false);
  });
});
