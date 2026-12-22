import { describe, expect, it } from "vitest";

import { buildsQuery, isRoutesQuery, routesQuery } from "./api";

const SESSION = "1c2d3e4f-5a6b-4c7d-8e9f-0a1b2c3d4e5f";
const APPLICATION = "2d3e4f5a-6b7c-4d8e-9fa0-1b2c3d4e5f6a";

describe("isRoutesQuery", () => {
  it("matches the routes of every application of the session only", () => {
    expect(isRoutesQuery(SESSION, routesQuery(SESSION, APPLICATION).queryKey)).toBe(true);
    expect(isRoutesQuery(SESSION, buildsQuery(SESSION, APPLICATION).queryKey)).toBe(false);
    expect(isRoutesQuery("other", routesQuery(SESSION, APPLICATION).queryKey)).toBe(false);
    expect(isRoutesQuery(SESSION, ["domains", SESSION])).toBe(false);
  });
});
