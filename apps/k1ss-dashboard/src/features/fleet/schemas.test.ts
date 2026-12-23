import { describe, expect, it } from "vitest";

import { summarySchema } from "../clusters/schemas";
import { nodesSchema, publicAddressesInputSchema } from "./schemas";

const node = {
  id: "7f3c1c0e-3f5e-4c53-9d1a-2f5d3b1d9a10",
  name: "agent-1",
  hostname: "agent-1.lab",
  site: "Main",
  siteId: "0b6f5a54-8d0e-4f43-8f1f-1a2b3c4d5e6f",
  address: "10.77.0.2",
  publicIpv4: { address: "203.0.113.7", source: "observed" },
  publicIpv6: { address: "2001:db8::7", source: "override" },
  applicationPlacement: "auto",
  version: "0.1.0",
  architecture: "x86_64",
  updateState: { state: "upToDate" },
  roles: ["gateway"],
  revoked: false,
};

describe("nodesSchema", () => {
  it("parses a node with observed IPv4 and override IPv6", () => {
    const [parsed] = nodesSchema.parse([node]);
    expect(parsed?.publicIpv4?.source).toBe("observed");
    expect(parsed?.publicIpv6?.source).toBe("override");
  });

  it("parses a machine that never reported its version", () => {
    const [parsed] = nodesSchema.parse([
      { ...node, version: null, architecture: null, updateState: null },
    ]);
    expect(parsed?.version).toBeNull();
  });

  it("requires the reason of a version gap", () => {
    expect(nodesSchema.safeParse([{ ...node, updateState: { state: "noRelease" } }]).success).toBe(
      false,
    );
  });

  it("rejects an unknown placement value", () => {
    expect(nodesSchema.safeParse([{ ...node, applicationPlacement: "deny" }]).success).toBe(false);
  });
});

describe("summarySchema", () => {
  it("parses a cluster reservation inactive for noWorker", () => {
    const parsed = summarySchema.parse({
      id: "5a1c1c0e-3f5e-4c53-9d1a-2f5d3b1d9a10",
      name: "lab",
      version: "v1.31",
      reservation: { active: false, reason: "noWorker" },
      podCidr: "10.42.0.0/16",
      serviceCidr: "10.43.0.0/16",
      inventory: null,
      observedAt: null,
      inventoryFresh: false,
      workerRemovals: [],
      namespaceOperations: [],
      nodes: [],
    });
    expect(parsed.reservation).toEqual({ active: false, reason: "noWorker" });
  });
});

describe("publicAddressesInputSchema", () => {
  it("turns empty fields into null so both overrides are always sent", () => {
    expect(publicAddressesInputSchema.parse({ ipv4: " ", ipv6: "2001:db8::1" })).toEqual({
      ipv4: null,
      ipv6: "2001:db8::1",
    });
  });
});
