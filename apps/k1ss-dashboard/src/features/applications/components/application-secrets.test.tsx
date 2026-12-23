import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { ApplicationSecrets } from "./application-secrets";

const PROVIDED = "0b1c2d3e-4f50-4617-8899-aabbccddeeff";
const TOKEN = "1c2d3e4f-5061-4728-99aa-bbccddeeff00";

const secrets = [
  {
    id: PROVIDED,
    name: "Vaulnaire database password",
    environmentId: null,
    version: 1,
    updatedAt: "2026-12-23T10:00:00Z",
  },
  {
    id: TOKEN,
    name: "Marnegrise token",
    environmentId: null,
    version: 2,
    updatedAt: "2026-12-23T10:00:00Z",
  },
];

describe("ApplicationSecrets", () => {
  const html = renderToStaticMarkup(
    <ApplicationSecrets
      applicationId="2d3e4f50-6172-4839-aabb-ccddeeff0011"
      environments={[]}
      databasePasswords={new Set([PROVIDED])}
      secrets={secrets}
      onChange={async () => {}}
    />,
  );

  it("labels a database password without claiming it was generated", () => {
    // The password of a database may be a secret the user provided.
    expect(html).not.toContain("Generated");
    expect(html.match(/Database password/g)).toHaveLength(1);
    expect(html).not.toContain("Rotate Vaulnaire database password");
  });

  it("keeps rotation for the other secrets", () => {
    expect(html).toContain("Rotate Marnegrise token");
  });
});
