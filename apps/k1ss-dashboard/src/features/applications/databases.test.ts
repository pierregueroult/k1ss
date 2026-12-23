import { describe, expect, it } from "vitest";

import {
  addDatabase,
  addProposals,
  changeConnectionVariable,
  connectionSettings,
  databaseUrlPreview,
  errorTargets,
  passwordSecretIds,
  postgresIdentifier,
  uniqueName,
} from "./databases";
import { configurationSchema, type Configuration } from "./schemas";

const API = "3f1d2c4b-5a6e-4f70-8a9b-0c1d2e3f4a5b";
const DB = "b195aec3-d2e6-4bf8-8c3d-8e9fa0b1c2d3";
const PG = "c2a6bfd4-e3f7-4c09-9d4e-9fa0b1c2d3e4";
const LINK = "e4c8d1f6-0519-4e2b-9f60-b1c2d3e4f5a6";
const SECRET = "5b3f4e6d-7c80-4b92-8cbd-2e3f4a5b6c7d";

const empty: Configuration = {
  name: "Hôtel Vaulnaire",
  description: "",
  components: [],
  environments: [],
  network: { endpoints: [], connections: [] },
  volumes: [],
};

describe("uniqueName", () => {
  it("numbers a taken name from 2", () => {
    expect(uniqueName("web", [])).toBe("web");
    expect(uniqueName("web", ["web", "web-2"])).toBe("web-3");
  });
});

describe("postgresIdentifier", () => {
  it("derives a valid PostgreSQL name", () => {
    expect(postgresIdentifier("Hôtel Vaulnaire")).toBe("hotel_vaulnaire");
    expect(postgresIdentifier("2026 booking-site")).toBe("_2026_booking_site");
    expect(postgresIdentifier("  ")).toBe("app");
    expect(postgresIdentifier("a".repeat(80))).toHaveLength(63);
  });
});

describe("addProposals", () => {
  const proposals = [
    { name: "web", context: ".", dockerfile: "apps/web/Dockerfile", port: 3000 },
    { name: "worker", context: "apps/worker", dockerfile: "apps/worker/Dockerfile", port: null },
  ];

  it("adds a Git service per proposal and a TCP endpoint when the port is known", () => {
    const result = addProposals(empty, "vaulnaire", "main", proposals);
    expect(result.components).toHaveLength(2);
    const [web, worker] = result.components;
    expect(web).toMatchObject({
      name: "web",
      kind: "service",
      image: null,
      replicas: 1,
      git: {
        repository: "vaulnaire",
        branch: "main",
        context: ".",
        dockerfile: "apps/web/Dockerfile",
      },
    });
    expect(worker?.git?.context).toBe("apps/worker");
    expect(result.network.endpoints).toEqual([
      { id: expect.any(String), name: "web", componentId: web?.id, port: 3000, protocol: "tcp" },
    ]);
    expect(configurationSchema.safeParse(result).success).toBe(true);
  });

  it("keeps names unique next to existing components and endpoints", () => {
    const first = addProposals(empty, "vaulnaire", "main", proposals);
    const second = addProposals(first, "vaulnaire", "main", proposals.slice(0, 1));
    expect(second.components.map(({ name }) => name)).toEqual(["web", "worker", "web-2"]);
    expect(second.network.endpoints.map(({ name }) => name)).toEqual(["web", "web-2"]);
  });
});

describe("addDatabase", () => {
  it("adds a Stateful PostgreSQL component with its endpoint and data volume", () => {
    const result = addDatabase(empty);
    const [database] = result.components;
    expect(database).toMatchObject({
      name: "postgres",
      kind: "stateful",
      image: null,
      replicas: 1,
      postgres: { version: 18, database: "hotel_vaulnaire", user: "hotel_vaulnaire" },
    });
    expect(database?.postgres?.passwordSecretId).toBeUndefined();
    expect(result.network.endpoints).toEqual([
      {
        id: expect.any(String),
        name: "postgres",
        componentId: database?.id,
        port: 5432,
        protocol: "tcp",
      },
    ]);
    expect(result.volumes).toEqual([
      {
        id: expect.any(String),
        name: "postgres-data",
        sizeMib: 1024,
        mount: { componentId: database?.id, path: "/var/lib/postgresql/data", readOnly: false },
      },
    ]);
    expect(configurationSchema.safeParse(result).success).toBe(true);
  });

  it("names a second database apart from the first", () => {
    const result = addDatabase(addDatabase(empty));
    expect(result.components.map(({ name }) => name)).toEqual(["postgres", "postgres-2"]);
    expect(result.network.endpoints.map(({ name }) => name)).toEqual(["postgres", "postgres-2"]);
    expect(result.volumes.map(({ name }) => name)).toEqual(["postgres-data", "postgres-2-data"]);
  });
});

describe("connection variables", () => {
  const connection = { id: LINK, sourceId: API, endpointId: PG };

  it("lists the six default names, enabled at run time only", () => {
    expect(connectionSettings(connection)).toEqual([
      { key: "databaseUrl", name: "DATABASE_URL", enabled: true, build: false },
      { key: "host", name: "PGHOST", enabled: true, build: false },
      { key: "port", name: "PGPORT", enabled: true, build: false },
      { key: "user", name: "PGUSER", enabled: true, build: false },
      { key: "password", name: "PGPASSWORD", enabled: true, build: false },
      { key: "database", name: "PGDATABASE", enabled: true, build: false },
    ]);
  });

  it("stores only the variables that differ from their default", () => {
    const renamed = changeConnectionVariable(connection, "password", { name: "DB_PASSWORD" });
    expect(renamed.variables).toEqual([
      { key: "password", name: "DB_PASSWORD", enabled: true, build: false },
    ]);
    expect(connectionSettings(renamed)[4]?.name).toBe("DB_PASSWORD");
  });

  it("drops the variables key once every variable is back to its default", () => {
    const renamed = changeConnectionVariable(connection, "host", { name: "DB_HOST" });
    const restored = changeConnectionVariable(renamed, "host", { name: "PGHOST" });
    expect(restored).toEqual(connection);
    expect("variables" in restored).toBe(false);
  });

  it("turns build off with a disabled variable", () => {
    const built = changeConnectionVariable(connection, "host", { build: true });
    const disabled = changeConnectionVariable(built, "host", { enabled: false });
    expect(disabled.variables).toEqual([
      { key: "host", name: "PGHOST", enabled: false, build: false },
    ]);
  });
});

describe("databaseUrlPreview", () => {
  const postgres = { version: 18, database: "marnegrise", user: "booking" };
  const connection = { id: LINK, sourceId: API, endpointId: PG };

  it("masks the password", () => {
    expect(databaseUrlPreview(connectionSettings(connection), postgres, PG)).toBe(
      "postgresql://booking:••••@endpoint-c2a6bfd4e3f74c099d4e9fa0b1c2d3e4:5432/marnegrise",
    );
  });

  it("is absent when DATABASE_URL is disabled", () => {
    const disabled = changeConnectionVariable(connection, "databaseUrl", { enabled: false });
    expect(databaseUrlPreview(connectionSettings(disabled), postgres, PG)).toBeNull();
  });
});

function connected(): Configuration {
  const withDb = addDatabase(empty);
  const database = withDb.components[0];
  const endpoint = withDb.network.endpoints[0];
  return {
    ...withDb,
    components: [
      ...withDb.components.map((component) =>
        component.postgres
          ? { ...component, id: DB, postgres: { ...component.postgres, passwordSecretId: SECRET } }
          : component,
      ),
      { id: API, name: "api", kind: "service", image: "nginx:1", replicas: 1 },
    ],
    network: {
      endpoints: endpoint ? [{ ...endpoint, id: PG, componentId: DB }] : [],
      connections: [{ id: LINK, sourceId: API, endpointId: PG }],
    },
    volumes: withDb.volumes.map((volume) =>
      volume.mount && database
        ? { ...volume, mount: { ...volume.mount, componentId: DB } }
        : volume,
    ),
  };
}

describe("passwordSecretIds", () => {
  it("lists the password secrets of the databases", () => {
    expect([...passwordSecretIds(connected())]).toEqual([SECRET]);
  });
});

describe("errorTargets", () => {
  const ENVIRONMENT = "6c405f7e-8d91-4ca3-9dce-3f4a5b6c7d8e";
  const CLUSTER = "7d516a8f-9ea2-4db4-8edf-4a5b6c7d8e9f";

  function withHostVariable(): Configuration {
    const value = connected();
    return {
      ...value,
      environments: [
        {
          id: ENVIRONMENT,
          name: "Production",
          clusterId: CLUSTER,
          namespace: "marnegrise",
          overrides: {},
          variables: [
            { componentId: API, name: "PGHOST", value: "x", build: false, runtime: true },
          ],
          secretBindings: [],
          routes: [],
        },
      ],
    };
  }

  it("points a taken name at the connection that injects it", () => {
    expect(errorTargets("PGHOST is already defined for api", withHostVariable())).toEqual({
      components: [],
      connections: [LINK],
    });
  });

  it("points a frozen database at the database that changed", () => {
    const saved = connected();
    const changed: Configuration = {
      ...saved,
      components: saved.components.map((component) =>
        component.postgres
          ? { ...component, postgres: { ...component.postgres, version: 17 } }
          : component,
      ),
    };
    expect(
      errorTargets("The PostgreSQL settings of an existing database cannot change", changed, saved),
    ).toEqual({ components: [DB], connections: [] });
  });

  it("leaves a PostgreSQL message to the form when it cannot tell the database", () => {
    expect(
      errorTargets("Too many secrets are named after this PostgreSQL component", connected()),
    ).toBeNull();
  });

  it("points a database rule at the database that breaks it", () => {
    const value = connected();
    const broken: Configuration = {
      ...value,
      components: value.components.map((component) =>
        component.postgres ? { ...component, replicas: 2 } : component,
      ),
    };
    expect(
      errorTargets(
        "A PostgreSQL component needs one replica and a writable volume mounted at /var/lib/postgresql/data",
        broken,
      ),
    ).toEqual({ components: [DB], connections: [] });
  });

  it("points a connection variable message at its connection only", () => {
    const value = connected();
    const broken: Configuration = {
      ...value,
      network: {
        ...value.network,
        connections: value.network.connections.map((connection) =>
          changeConnectionVariable(connection, "password", { enabled: false }),
        ),
      },
    };
    expect(
      errorTargets("DATABASE_URL needs the password variable of its connection", broken),
    ).toEqual({ components: [], connections: [LINK] });
    expect(
      errorTargets("DATABASE_URL needs the password variable of its connection", connected()),
    ).toBeNull();
  });

  it("leaves variables on a connection to another component to the form", () => {
    expect(
      errorTargets(
        "Connection variables need an endpoint of a PostgreSQL component",
        withHostVariable(),
      ),
    ).toBeNull();
  });

  it("leaves other messages to the form", () => {
    expect(errorTargets("Application not found", connected())).toBeNull();
  });
});
