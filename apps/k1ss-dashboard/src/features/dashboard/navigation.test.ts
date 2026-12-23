import { readFileSync } from "node:fs";

import { describe, expect, it } from "vitest";

import { dashboardRedirect, navigation } from "./navigation";

const HIDDEN_PAGES = [
  "activity",
  "automations",
  "backups",
  "deployments",
  "gateways",
  "network",
  "secrets",
  "storage",
];

const routeTree = readFileSync(new URL("../../routeTree.gen.ts", import.meta.url), "utf8");
const entries = navigation.flatMap(({ items }) => [...items]);

describe("navigation", () => {
  it("lists only the pages that have content", () => {
    expect(navigation.map(({ label, items }) => [label, items.map((item) => item.label)])).toEqual([
      ["Infrastructure", ["Fleet", "Clusters", "Domains"]],
      ["Delivery", ["Repositories", "Applications"]],
      ["Operations", ["Observability"]],
      ["Management", ["Users"]],
      ["System", ["Settings"]],
    ]);
  });

  it("only links to routes that exist", () => {
    for (const { to } of entries) {
      expect(routeTree).toContain(`path: '${to}'`);
    }
  });

  it.each(HIDDEN_PAGES)("has no route for the empty page %s", (page) => {
    expect(routeTree).not.toContain(`path: '/${page}'`);
  });

  it("redirects only to visible pages", () => {
    expect(dashboardRedirect("/storage")).toBeUndefined();
    expect(dashboardRedirect("/domains")).toBe("/domains");
  });
});
