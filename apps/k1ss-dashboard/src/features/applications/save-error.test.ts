import { describe, expect, it } from "vitest";

import { ApiError } from "../auth/api";
import { ConfigurationError } from "./api";
import { changeConnectionVariable } from "./databases";
import { visibleSaveError } from "./save-error";
import type { Configuration } from "./schemas";

const API = "3f1d2c4b-5a6e-4f70-8a9b-0c1d2e3f4a5b";
const DB = "b195aec3-d2e6-4bf8-8c3d-8e9fa0b1c2d3";
const PG = "c2a6bfd4-e3f7-4c09-9d4e-9fa0b1c2d3e4";
const LINK = "e4c8d1f6-0519-4e2b-9f60-b1c2d3e4f5a6";
const DATA = "d3b7c0e5-f408-4d1a-8e5f-a0b1c2d3e4f5";
const URL_NEEDS_PASSWORD = "DATABASE_URL needs the password variable of its connection";

const fixed: Configuration = {
  name: "Auberge de Marnegrise",
  description: "",
  components: [
    { id: API, name: "api", kind: "service", image: "nginx:1", replicas: 1 },
    {
      id: DB,
      name: "postgres",
      kind: "stateful",
      image: null,
      replicas: 1,
      postgres: { version: 18, database: "marnegrise", user: "marnegrise" },
    },
  ],
  environments: [],
  network: {
    endpoints: [{ id: PG, name: "postgres", componentId: DB, port: 5432, protocol: "tcp" }],
    connections: [{ id: LINK, sourceId: API, endpointId: PG }],
  },
  volumes: [
    {
      id: DATA,
      name: "postgres-data",
      sizeMib: 1024,
      mount: { componentId: DB, path: "/var/lib/postgresql/data", readOnly: false },
    },
  ],
};

const broken: Configuration = {
  ...fixed,
  network: {
    ...fixed.network,
    connections: fixed.network.connections.map((connection) =>
      changeConnectionVariable(connection, "password", { enabled: false }),
    ),
  },
};

describe("visibleSaveError", () => {
  it("shows nothing without an error", () => {
    expect(visibleSaveError(null, fixed, false)).toBeNull();
  });

  it("keeps a validation error while the draft still breaks the rule", () => {
    const error = new ConfigurationError(URL_NEEDS_PASSWORD);
    expect(visibleSaveError(error, broken, true)).toBe(URL_NEEDS_PASSWORD);
  });

  it("drops a validation error once the user fixes the draft", () => {
    const error = new ConfigurationError(URL_NEEDS_PASSWORD);
    expect(visibleSaveError(error, fixed, true)).toBeNull();
  });

  it("keeps a server error until the next edit", () => {
    const error = new ApiError(400, "Environment cluster does not exist");
    expect(visibleSaveError(error, fixed, false)).toBe("Environment cluster does not exist");
    expect(visibleSaveError(error, fixed, true)).toBeNull();
  });
});
