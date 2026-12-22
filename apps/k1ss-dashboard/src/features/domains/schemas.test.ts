import { describe, expect, it } from "vitest";

import {
  domainInputSchema,
  domainSchema,
  hostnameFrom,
  hostnameSchema,
  pathSchema,
  splitHostname,
  subdomainError,
} from "./schemas";

const CLUSTER = "7d516a8f-9ea2-4db4-8edf-4a5b6c7d8e9f";

const domain = {
  id: "6c405f7e-8d91-4ca3-9dce-3f4a5b6c7d8e",
  name: "hotel-vaulnaire.test",
  clusterId: CLUSTER,
  status: "pending",
  message: null,
  checkedAt: null,
  createdAt: "2026-12-22T10:00:00.123456Z",
  instructions: [
    { name: "*.hotel-vaulnaire.test", kind: "A", value: "203.0.113.7", optional: false },
    { name: "*.hotel-vaulnaire.test", kind: "AAAA", value: "2001:db8::7", optional: true },
    { name: "hotel-vaulnaire.test", kind: "A", value: "203.0.113.7", optional: true },
  ],
};

describe("domainSchema", () => {
  it("reads a domain with its DNS records", () => {
    const parsed = domainSchema.parse(domain);
    expect(parsed.instructions).toHaveLength(3);
    expect(parsed.instructions[1]).toMatchObject({ kind: "AAAA", optional: true });
  });

  it("reads a checked domain in error with its message", () => {
    const parsed = domainSchema.parse({
      ...domain,
      status: "error",
      message: "k1ss-check.hotel-vaulnaire.test points to 198.51.100.4",
      checkedAt: "2026-12-22T10:10:00Z",
      instructions: [],
    });
    expect(parsed.status).toBe("error");
    expect(parsed.instructions).toEqual([]);
  });

  it("rejects an unknown status or record kind", () => {
    expect(domainSchema.safeParse({ ...domain, status: "active" }).success).toBe(false);
    const instructions = [{ ...domain.instructions[0], kind: "CNAME" }];
    expect(domainSchema.safeParse({ ...domain, instructions }).success).toBe(false);
  });
});

describe("domainInputSchema", () => {
  it("lowercases the name", () => {
    expect(domainInputSchema.parse({ name: " Hotel-Vaulnaire.TEST ", clusterId: CLUSTER })).toEqual(
      { name: "hotel-vaulnaire.test", clusterId: CLUSTER },
    );
  });

  it("refuses an invalid domain with the API message", () => {
    for (const name of ["localhost", "*.hotel.test", "1.2.3.4", "-a.test", "a_b.test", "a..test"]) {
      const result = domainInputSchema.safeParse({ name, clusterId: CLUSTER });
      expect(result.error?.issues[0]?.message, name).toBe("Enter a domain such as example.com");
    }
  });

  it("asks for a cluster", () => {
    const result = domainInputSchema.safeParse({ name: "hotel.test", clusterId: "" });
    expect(result.error?.issues[0]?.message).toBe("Select a cluster.");
  });
});

describe("route names", () => {
  it("builds the hostname from the subdomain and the domain", () => {
    expect(hostnameFrom("reservations", "hotel-vaulnaire.test")).toBe(
      "reservations.hotel-vaulnaire.test",
    );
    expect(hostnameFrom(" Api.V2 ", "hotel-vaulnaire.test")).toBe("api.v2.hotel-vaulnaire.test");
    expect(hostnameFrom("", "hotel-vaulnaire.test")).toBe("");
  });

  it("splits a hostname on the most specific domain", () => {
    const domains = ["hotel-vaulnaire.test", "eu.hotel-vaulnaire.test"];
    expect(splitHostname("api.eu.hotel-vaulnaire.test", domains)).toEqual({
      domain: "eu.hotel-vaulnaire.test",
      subdomain: "api",
    });
    expect(splitHostname("www.marnegrise.test", domains)).toEqual({
      domain: null,
      subdomain: "www.marnegrise.test",
    });
    expect(splitHostname("hotel-vaulnaire.test", domains).domain).toBeNull();
  });

  it("refuses an invalid subdomain with the API message", () => {
    const message = "Enter a hostname such as app.example.com";
    for (const subdomain of ["-api", "api-", "a_b", "a..b", "*", "a".repeat(64), "api/"]) {
      expect(subdomainError(subdomain, "hotel-vaulnaire.test"), subdomain).toBe(message);
    }
    expect(subdomainError("", "hotel-vaulnaire.test")).toBe(message);
    expect(subdomainError("reservations", "hotel-vaulnaire.test")).toBeUndefined();
  });

  it("lowercases a hostname and refuses an invalid one", () => {
    expect(hostnameSchema.parse("Reservations.Hotel-Vaulnaire.test")).toBe(
      "reservations.hotel-vaulnaire.test",
    );
    expect(hostnameSchema.safeParse("hotel").error?.issues[0]?.message).toBe(
      "Enter a hostname such as app.example.com",
    );
  });

  it("normalizes a path like the API", () => {
    expect(pathSchema.parse("")).toBe("/");
    expect(pathSchema.parse("/")).toBe("/");
    expect(pathSchema.parse("/api/")).toBe("/api");
    expect(pathSchema.parse("/api/v1.2/a_b-c~d")).toBe("/api/v1.2/a_b-c~d");
    for (const path of ["api", "//", "/api//v1", "/a b", "/a/../b", "/.", `/${"a".repeat(256)}`]) {
      expect(pathSchema.safeParse(path).error?.issues[0]?.message, path).toBe(
        "Enter a path such as /api",
      );
    }
  });
});
