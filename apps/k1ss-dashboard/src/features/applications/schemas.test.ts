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
