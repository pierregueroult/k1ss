import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { NetworkingFields } from "./networking-fields";

const DB = "b195aec3-d2e6-4bf8-8c3d-8e9fa0b1c2d3";
const WEB = "4a2e3d5c-6b7f-4a81-9bac-1d2e3f4a5b6c";

function portInputs(componentId: string, postgres: boolean) {
  const html = renderToStaticMarkup(
    <NetworkingFields
      components={[
        {
          id: componentId,
          name: "target",
          kind: "stateful",
          image: postgres ? null : "nginx:1",
          replicas: 1,
          ...(postgres ? { postgres: { version: 18, database: "app", user: "app" } } : {}),
        },
      ]}
      network={{
        endpoints: [
          { id: crypto.randomUUID(), name: "target", componentId, port: 5432, protocol: "tcp" },
        ],
        connections: [],
      }}
      connectionErrors={new Map()}
      onChange={() => {}}
    />,
  );
  return (html.match(/<input[^>]*type="number"[^>]*>/g) ?? []).join("");
}

describe("NetworkingFields", () => {
  it("locks the port of a database endpoint", () => {
    expect(portInputs(DB, true)).toContain('disabled=""');
    expect(portInputs(DB, true)).toContain('aria-readonly="true"');
  });

  it("leaves the port of another endpoint editable", () => {
    expect(portInputs(WEB, false)).not.toMatch(/\s(disabled|readonly)=""/i);
  });
});
