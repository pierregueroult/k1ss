import { describe, expect, it } from "vitest";

import {
  bindingSchema,
  buildSchema,
  configurationSchema,
  environmentRoutesSchema,
  variableSchema,
} from "./schemas";

const API = "3f1d2c4b-5a6e-4f70-8a9b-0c1d2e3f4a5b";
const WEB = "4a2e3d5c-6b7f-4a81-9bac-1d2e3f4a5b6c";
const SECRET = "5b3f4e6d-7c80-4b92-8cbd-2e3f4a5b6c7d";
const HTTP = "8e627b90-afb3-4ec5-9f0a-5b6c7d8e9fa0";
const DNS = "9f738ca1-b0c4-4fd6-8a1b-6c7d8e9fa0b1";
const ROUTE = "a0849db2-c1d5-4ae7-9b2c-7d8e9fa0b1c2";

const build = {
  id: "a".repeat(64),
  component: API,
  repository: "vaulnaire",
  commit: "0123456789abcdef0123456789abcdef01234567",
  phase: "queued",
  image: null,
  error: null,
  startedAt: null,
  finishedAt: null,
};

describe("buildSchema", () => {
  it("accepts a queued build that has not started", () => {
    expect(buildSchema.parse(build).phase).toBe("queued");
  });

  it("reads a build listed without its error, as members see it", () => {
    const { error: _error, ...listed } = { ...build, phase: "failed" };
    expect(buildSchema.parse(listed).error).toBeNull();
  });

  it("rejects an unknown phase", () => {
    expect(buildSchema.safeParse({ ...build, phase: "paused" }).success).toBe(false);
  });

  it("rejects an identifier that is not 64 lowercase hex characters", () => {
    expect(buildSchema.safeParse({ ...build, id: "A".repeat(64) }).success).toBe(false);
  });
});

describe("variableSchema", () => {
  const variable = { componentId: API, name: "MODE", value: "production" };

  it("uses a new variable at run time only by default", () => {
    expect(variableSchema.parse(variable)).toMatchObject({ build: false, runtime: true });
  });

  it("requires build or runtime", () => {
    const result = variableSchema.safeParse({ ...variable, build: false, runtime: false });
    expect(result.success).toBe(false);
    expect(result.error?.issues[0]?.message).toBe(
      "A variable must be used at build time, at run time or both",
    );
  });

  it("caps the value at 4096 bytes and refuses NUL", () => {
    expect(variableSchema.safeParse({ ...variable, value: "é".repeat(2048) }).success).toBe(true);
    expect(variableSchema.safeParse({ ...variable, value: "é".repeat(2049) }).success).toBe(false);
    expect(variableSchema.safeParse({ ...variable, value: "a\0b" }).success).toBe(false);
  });

  it("refuses a name that is not an environment variable", () => {
    expect(variableSchema.safeParse({ ...variable, name: "1MODE" }).success).toBe(false);
  });
});

describe("bindingSchema", () => {
  const binding = { componentId: API, variable: "NPM_TOKEN", secretId: SECRET };

  it("reads a pre-lot 2 binding as runtime only with a BuildKit secret", () => {
    expect(bindingSchema.parse(binding)).toMatchObject({
      build: false,
      runtime: true,
      buildMode: "secret",
    });
  });

  it("refuses a build argument for a secret not used at build time", () => {
    expect(bindingSchema.safeParse({ ...binding, buildMode: "argument" }).success).toBe(false);
  });
});

function configuration(environment: Record<string, unknown>) {
  return {
    name: "Hotel Vaulnaire",
    description: "",
    components: [
      {
        id: API,
        name: "api",
        kind: "service",
        image: null,
        git: { repository: "vaulnaire", branch: "main", context: ".", dockerfile: "Dockerfile" },
        replicas: 1,
      },
      { id: WEB, name: "web", kind: "service", image: "nginx:1", replicas: 1 },
    ],
    network: {
      endpoints: [
        { id: HTTP, name: "http", componentId: WEB, port: 8080, protocol: "tcp" },
        { id: DNS, name: "dns", componentId: API, port: 53, protocol: "udp" },
      ],
      connections: [],
    },
    environments: [
      {
        id: "6c405f7e-8d91-4ca3-9dce-3f4a5b6c7d8e",
        name: "Production",
        clusterId: "7d516a8f-9ea2-4db4-8edf-4a5b6c7d8e9f",
        namespace: "vaulnaire",
        overrides: {},
        ...environment,
      },
    ],
  };
}

describe("configurationSchema", () => {
  it("defaults variables to an empty list", () => {
    expect(configurationSchema.parse(configuration({})).environments[0]?.variables).toEqual([]);
  });

  it("refuses build variables on a component without a Git source", () => {
    const result = configurationSchema.safeParse(
      configuration({
        variables: [{ componentId: WEB, name: "MODE", value: "x", build: true, runtime: true }],
      }),
    );
    expect(result.error?.issues[0]?.message).toBe("Build variables need a Git source");
  });

  it("refuses the same name twice in a component across variables and bindings", () => {
    const result = configurationSchema.safeParse(
      configuration({
        variables: [{ componentId: API, name: "TOKEN", value: "x" }],
        secretBindings: [{ componentId: API, variable: "TOKEN", secretId: SECRET }],
      }),
    );
    expect(result.success).toBe(false);
  });

  it("caps variables at 128 and secret bindings at 64 per environment", () => {
    const variables = (count: number) =>
      Array.from({ length: count }, (_, index) => ({
        componentId: API,
        name: `VARIABLE_${index}`,
        value: "x",
      }));
    const bindings = (count: number) =>
      Array.from({ length: count }, (_, index) => ({
        componentId: WEB,
        variable: `SECRET_${index}`,
        secretId: SECRET,
      }));
    expect(
      configurationSchema.safeParse(
        configuration({ variables: variables(128), secretBindings: bindings(64) }),
      ).success,
    ).toBe(true);
    expect(
      configurationSchema.safeParse(configuration({ variables: variables(129) })).success,
    ).toBe(false);
    expect(
      configurationSchema.safeParse(configuration({ secretBindings: bindings(65) })).success,
    ).toBe(false);
  });
});

describe("routes", () => {
  const route = {
    id: ROUTE,
    endpointId: HTTP,
    hostname: "reservations.hotel-vaulnaire.test",
    path: "/",
  };

  it("reads an environment saved before routes as an empty list", () => {
    expect(configurationSchema.parse(configuration({})).environments[0]?.routes).toEqual([]);
  });

  it("keeps the routes of a configuration unchanged", () => {
    const parsed = configurationSchema.parse(configuration({ routes: [route] }));
    expect(parsed.environments[0]?.routes).toEqual([route]);
    expect(configurationSchema.parse(parsed).environments[0]?.routes).toEqual([route]);
  });

  it("normalizes the hostname and the path like the API", () => {
    const parsed = configurationSchema.parse(
      configuration({
        routes: [{ ...route, hostname: "Reservations.Hotel-Vaulnaire.TEST", path: "/api/" }],
      }),
    );
    expect(parsed.environments[0]?.routes[0]).toMatchObject({
      hostname: "reservations.hotel-vaulnaire.test",
      path: "/api",
    });
  });

  it("needs a TCP endpoint of the application", () => {
    const result = configurationSchema.safeParse(
      configuration({ routes: [{ ...route, endpointId: DNS }] }),
    );
    expect(result.error?.issues[0]?.message).toBe(
      "A route needs a TCP endpoint of this application",
    );
  });

  it("refuses the same hostname and path twice in an environment", () => {
    const result = configurationSchema.safeParse(
      configuration({ routes: [route, { ...route, id: SECRET, path: "" }] }),
    );
    expect(result.error?.issues[0]?.message).toBe(
      "Each hostname and path pair must be unique in an environment",
    );
  });

  it("caps routes at 32 per environment", () => {
    const routes = Array.from({ length: 33 }, (_, index) => ({
      ...route,
      id: crypto.randomUUID(),
      path: `/r${index}`,
    }));
    expect(
      configurationSchema.safeParse(configuration({ routes: routes.slice(0, 32) })).success,
    ).toBe(true);
    expect(configurationSchema.safeParse(configuration({ routes })).error?.issues[0]?.message).toBe(
      "An environment can define at most 32 routes",
    );
  });
});

describe("environmentRoutesSchema", () => {
  const status = {
    id: ROUTE,
    endpointId: HTTP,
    hostname: "reservations.hotel-vaulnaire.test",
    path: "/",
    status: "waitingDns",
    dnsStatus: "error",
    message: "reservations.hotel-vaulnaire.test points to 198.51.100.4",
    checkedAt: "2026-12-22T10:10:00.5Z",
    certificate: null,
    certificateMessage: null,
    reachable: null,
    reachableMessage: null,
  };

  it("reads a route waiting for its DNS records", () => {
    const [environment] = environmentRoutesSchema.parse([{ environmentId: DNS, routes: [status] }]);
    expect(environment?.routes[0]).toMatchObject({ status: "waitingDns", dnsStatus: "error" });
  });

  it("reads an active route with its certificate and probe", () => {
    const [environment] = environmentRoutesSchema.parse([
      {
        environmentId: DNS,
        routes: [
          {
            ...status,
            status: "active",
            dnsStatus: "verified",
            message: null,
            certificate: "issued",
            reachable: false,
            reachableMessage: "Connection refused",
          },
        ],
      },
    ]);
    expect(environment?.routes[0]).toMatchObject({ certificate: "issued", reachable: false });
  });

  it("rejects an unknown state", () => {
    expect(
      environmentRoutesSchema.safeParse([
        { environmentId: DNS, routes: [{ ...status, status: "ready" }] },
      ]).success,
    ).toBe(false);
  });
});

const DB = "b195aec3-d2e6-4bf8-8c3d-8e9fa0b1c2d3";
const PG = "c2a6bfd4-e3f7-4c09-9d4e-9fa0b1c2d3e4";
const DATA = "d3b7c0e5-f408-4d1a-8e5f-a0b1c2d3e4f5";
const LINK = "e4c8d1f6-0519-4e2b-9f60-b1c2d3e4f5a6";

function withDatabase(
  connection: Record<string, unknown> = {},
  environment: Record<string, unknown> = {},
  postgres: Record<string, unknown> = {},
  database: Record<string, unknown> = {},
) {
  const base = configuration(environment);
  return {
    ...base,
    components: [
      ...base.components,
      {
        id: DB,
        name: "database",
        kind: "stateful",
        image: null,
        replicas: 1,
        postgres: { version: 18, database: "marnegrise", user: "marnegrise", ...postgres },
        ...database,
      },
    ],
    network: {
      endpoints: [
        ...base.network.endpoints,
        { id: PG, name: "database", componentId: DB, port: 5432, protocol: "tcp" },
      ],
      connections: [{ id: LINK, sourceId: API, endpointId: PG, ...connection }],
    },
    volumes: [
      {
        id: DATA,
        name: "database-data",
        sizeMib: 1024,
        mount: { componentId: DB, path: "/var/lib/postgresql/data", readOnly: false },
      },
    ],
  };
}

function firstIssue(value: unknown) {
  return configurationSchema.safeParse(value).error?.issues[0]?.message;
}

describe("postgres components", () => {
  it("keeps the postgres block and its password secret", () => {
    const parsed = configurationSchema.parse(withDatabase({}, {}, { passwordSecretId: SECRET }));
    expect(parsed.components[2]?.postgres).toEqual({
      version: 18,
      database: "marnegrise",
      user: "marnegrise",
      passwordSecretId: SECRET,
    });
  });

  it("accepts versions 15 to 19 only", () => {
    const at = (version: number) => withDatabase({}, {}, { version });
    expect(configurationSchema.safeParse(at(15)).success).toBe(true);
    expect(configurationSchema.safeParse(at(19)).success).toBe(true);
    expect(firstIssue(at(14))).toBe("PostgreSQL versions 15 to 19 are supported");
    expect(firstIssue(at(20))).toBe("PostgreSQL versions 15 to 19 are supported");
  });

  it("refuses a database name that PostgreSQL would quote", () => {
    expect(firstIssue(withDatabase({}, {}, { database: "1hotel" }))).toBe(
      "A PostgreSQL database or user name has 1 to 63 lowercase letters, digits or _ and does not start with a digit",
    );
  });

  it("needs a writable volume mounted on the data directory", () => {
    const value = withDatabase();
    value.volumes = [];
    expect(firstIssue(value)).toBe(
      "A PostgreSQL component needs one replica and a writable volume mounted at /var/lib/postgresql/data",
    );
  });

  it("needs its endpoint on TCP port 5432", () => {
    const value = withDatabase();
    const endpoint = value.network.endpoints[2];
    if (endpoint) endpoint.port = 5433;
    expect(firstIssue(value)).toBe("The endpoint of a PostgreSQL component uses TCP port 5432");
  });

  it("refuses the variables that k1ss sets on the database", () => {
    expect(
      firstIssue(
        withDatabase({}, { variables: [{ componentId: DB, name: "PGDATA", value: "x" }] }),
      ),
    ).toBe(
      "POSTGRES_PASSWORD, POSTGRES_USER, POSTGRES_DB and PGDATA are set by k1ss on a PostgreSQL component",
    );
  });
});

describe("connection variables", () => {
  const variable = (key: string, name: string, enabled = true, build = false) => ({
    key,
    name,
    enabled,
    build,
  });

  it("keeps a connection without overrides free of the variables key", () => {
    const parsed = configurationSchema.parse(withDatabase());
    expect(parsed.network.connections[0]).toEqual({ id: LINK, sourceId: API, endpointId: PG });
  });

  it("keeps the overrides of a connection", () => {
    const variables = [variable("password", "DB_PASSWORD")];
    const parsed = configurationSchema.parse(withDatabase({ variables }));
    expect(parsed.network.connections[0]?.variables).toEqual(variables);
  });

  it("refuses an unknown key", () => {
    expect(
      configurationSchema.safeParse(withDatabase({ variables: [variable("socket", "PGSOCKET")] }))
        .success,
    ).toBe(false);
  });

  it("refuses a key used twice or an invalid name", () => {
    const message =
      "Each connection variable needs a key used once and a valid environment variable name";
    expect(
      firstIssue(withDatabase({ variables: [variable("host", "A"), variable("host", "B")] })),
    ).toBe(message);
    expect(firstIssue(withDatabase({ variables: [variable("host", "1HOST")] }))).toBe(message);
  });

  it("needs the password variable for DATABASE_URL", () => {
    expect(
      firstIssue(withDatabase({ variables: [variable("password", "PGPASSWORD", false)] })),
    ).toBe("DATABASE_URL needs the password variable of its connection");
    expect(
      configurationSchema.safeParse(
        withDatabase({
          variables: [
            variable("password", "PGPASSWORD", false),
            variable("databaseUrl", "DATABASE_URL", false),
          ],
        }),
      ).success,
    ).toBe(true);
  });

  it("needs a Git source on the source component for build variables", () => {
    const value = withDatabase({ variables: [variable("host", "PGHOST", true, true)] });
    const connection = value.network.connections[0];
    if (connection) connection.sourceId = WEB;
    expect(firstIssue(value)).toBe("Build variables need a Git source");
  });

  it("refuses variables on a connection to another component", () => {
    const value = withDatabase({ variables: [variable("host", "PGHOST")] });
    const connection = value.network.connections[0];
    if (connection) connection.endpointId = HTTP;
    expect(firstIssue(value)).toBe(
      "Connection variables need an endpoint of a PostgreSQL component",
    );
  });

  it("refuses a name the source already gets from an environment", () => {
    expect(
      firstIssue(
        withDatabase({}, { variables: [{ componentId: API, name: "PGHOST", value: "x" }] }),
      ),
    ).toBe("PGHOST is already defined for api");
  });

  it("ignores a disabled variable whose name is taken", () => {
    expect(
      configurationSchema.safeParse(
        withDatabase(
          { variables: [variable("host", "PGHOST", false)] },
          { variables: [{ componentId: API, name: "PGHOST", value: "x" }] },
        ),
      ).success,
    ).toBe(true);
  });
});

describe("fix round 1: pre-lot 4 configurations and database rules", () => {
  it("round-trips a configuration saved before databases byte for byte", () => {
    // Keys in the order the server serializes them.
    const { name, description, components, environments } = configuration({
      variables: [],
      secretBindings: [],
      routes: [],
    });
    const old = {
      name,
      description,
      components,
      environments,
      network: {
        endpoints: [{ id: HTTP, name: "http", componentId: WEB, port: 8080, protocol: "tcp" }],
        connections: [{ id: LINK, sourceId: API, endpointId: HTTP }],
      },
      volumes: [],
    };
    const serialized = JSON.parse(JSON.stringify(configurationSchema.parse(old)));
    expect(serialized).toStrictEqual(old);
    expect(JSON.stringify(configurationSchema.parse(old))).toBe(JSON.stringify(old));
  });

  it("needs a Stateful database without image", () => {
    const shape =
      "A PostgreSQL component is Stateful, without image, Git source or readiness probe";
    expect(firstIssue(withDatabase({}, {}, {}, { image: "postgres:18" }))).toBe(shape);
    expect(firstIssue(withDatabase({}, {}, {}, { kind: "service" }))).toBe(shape);
  });

  it("refuses several replicas, in the component or in an environment", () => {
    const message =
      "A PostgreSQL component needs one replica and a writable volume mounted at /var/lib/postgresql/data";
    expect(firstIssue(withDatabase({}, {}, {}, { replicas: 2 }))).toBe(message);
    expect(
      firstIssue(withDatabase({}, { overrides: { [DB]: { image: null, replicas: 3 } } })),
    ).toBe(
      "An environment cannot change the image of a PostgreSQL component or give it several replicas",
    );
  });

  it("refuses a name injected twice into one source by two connections", () => {
    const value = withDatabase();
    const OTHER = "f5d9e207-162a-4f3c-a071-c2d3e4f5a6b7";
    const OTHER_PG = "06eaf318-273b-4a4d-b182-d3e4f5a6b7c8";
    const OTHER_DATA = "17fb0429-384c-4b5e-8293-e4f5a6b7c8d9";
    value.components.push({
      id: OTHER,
      name: "archive",
      kind: "stateful",
      image: null,
      replicas: 1,
      postgres: { version: 18, database: "archive", user: "archive" },
    });
    value.network.endpoints.push({
      id: OTHER_PG,
      name: "archive",
      componentId: OTHER,
      port: 5432,
      protocol: "tcp",
    });
    value.network.connections.push({
      id: "28005b3a-495d-4c6f-93a4-f5a6b7c8d9e0",
      sourceId: API,
      endpointId: OTHER_PG,
    });
    value.volumes.push({
      id: OTHER_DATA,
      name: "archive-data",
      sizeMib: 1024,
      mount: { componentId: OTHER, path: "/var/lib/postgresql/data", readOnly: false },
    });
    expect(firstIssue(value)).toBe("DATABASE_URL is already defined for api");
  });

  it("refuses POSTGRES_* names on a database that connects to another one", () => {
    const ARCHIVE = "f5d9e207-162a-4f3c-a071-c2d3e4f5a6b7";
    const ARCHIVE_PG = "06eaf318-273b-4a4d-b182-d3e4f5a6b7c8";
    const value = withDatabase({
      sourceId: DB,
      endpointId: ARCHIVE_PG,
      variables: [{ key: "user", name: "POSTGRES_USER", enabled: true, build: false }],
    });
    value.components.push({
      id: ARCHIVE,
      name: "archive",
      kind: "stateful",
      image: null,
      replicas: 1,
      postgres: { version: 18, database: "archive", user: "archive" },
    });
    value.network.endpoints.push({
      id: ARCHIVE_PG,
      name: "archive",
      componentId: ARCHIVE,
      port: 5432,
      protocol: "tcp",
    });
    value.volumes.push({
      id: "17fb0429-384c-4b5e-8293-e4f5a6b7c8d9",
      name: "archive-data",
      sizeMib: 1024,
      mount: { componentId: ARCHIVE, path: "/var/lib/postgresql/data", readOnly: false },
    });
    expect(firstIssue(value)).toBe("POSTGRES_USER is already defined for database");
  });

  it("caps a connection at six variables", () => {
    const keys = ["databaseUrl", "host", "port", "user", "password", "database", "host"];
    const result = configurationSchema.safeParse(
      withDatabase({
        variables: keys.map((key, index) => ({
          key,
          name: `NAME_${index}`,
          enabled: true,
          build: false,
        })),
      }),
    );
    expect(result.error?.issues[0]).toMatchObject({
      code: "too_big",
      path: ["network", "connections", 0, "variables"],
    });
  });
});
