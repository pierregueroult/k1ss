import { z } from "zod";

import { domainStatusSchema, hostnameSchema, pathSchema } from "../domains/schemas";

const VARIABLE = "Each variable needs a component and a unique environment variable name";
const BINDING = "Each secret binding needs a component, a secret and a unique environment variable";

export const nameSchema = z.string().trim().min(1).max(128);
const replicasSchema = z.number().int().min(0).max(65535);
const imageSchema = z.string().regex(/^[a-zA-Z0-9./_:@-]{1,512}$/);
const componentSchema = z.object({
  id: z.uuid(),
  name: nameSchema,
  kind: z.enum(["service", "stateful"]),
  image: imageSchema.nullable(),
  git: z
    .object({
      repository: z.string().min(1),
      branch: z.string().min(1),
      context: z.string().min(1),
      dockerfile: z.string().min(1),
    })
    .optional(),
  replicas: replicasSchema,
  cpuMillis: z.number().int().positive().max(4294967295).optional(),
  memoryMib: z.number().int().positive().max(4294967295).optional(),
  readiness: z
    .object({ port: z.number().int().min(1).max(65535), path: z.string().startsWith("/") })
    .optional(),
});

const overrideSchema = z.object({
  image: imageSchema.nullable(),
  replicas: replicasSchema.nullable(),
});

const variableName = /^[A-Za-z_][A-Za-z_0-9]{0,127}$/;
const USAGE = "A variable must be used at build time, at run time or both";
const ARGUMENT = "Only a secret used at build time can be passed as a build argument";

export const variableSchema = z
  .object({
    componentId: z.uuid(VARIABLE),
    name: z.string().regex(variableName, VARIABLE),
    value: z
      .string()
      .refine(
        (value) => !value.includes("\0") && new TextEncoder().encode(value).length <= 4096,
        "A variable value must contain at most 4096 bytes and no NUL",
      ),
    build: z.boolean().default(false),
    runtime: z.boolean().default(true),
  })
  .refine(({ build, runtime }) => build || runtime, USAGE);

export const bindingSchema = z
  .object({
    componentId: z.uuid(BINDING),
    variable: z.string().regex(variableName, BINDING),
    secretId: z.uuid(BINDING),
    build: z.boolean().default(false),
    runtime: z.boolean().default(true),
    buildMode: z.enum(["secret", "argument"]).default("secret"),
  })
  .refine(({ build, runtime }) => build || runtime, USAGE)
  .refine(({ build, buildMode }) => build || buildMode === "secret", ARGUMENT);

export type Variable = z.output<typeof variableSchema>;
export type Binding = z.output<typeof bindingSchema>;

export const secretSchema = z.object({
  id: z.uuid(),
  name: nameSchema,
  environmentId: z.uuid().nullable(),
  version: z.number().int().positive(),
  updatedAt: z.iso.datetime({ offset: true }),
});

export type Secret = z.output<typeof secretSchema>;

const ENDPOINT = "A route needs a TCP endpoint of this application";

const routeSchema = z.object({
  id: z.uuid(),
  endpointId: z.uuid(ENDPOINT),
  hostname: hostnameSchema,
  path: pathSchema.default("/"),
});

export type Route = z.output<typeof routeSchema>;

const environmentSchema = z.object({
  id: z.uuid(),
  name: nameSchema,
  clusterId: z.uuid(),
  namespace: z.string().max(63),
  overrides: z.record(z.uuid(), overrideSchema),
  variables: z
    .array(variableSchema)
    .max(128, "An environment can define at most 128 variables")
    .default([]),
  secretBindings: z
    .array(bindingSchema)
    .max(64, "An environment can define at most 64 secret bindings")
    .default([]),
  routes: z.array(routeSchema).max(32, "An environment can define at most 32 routes").default([]),
});

const endpointSchema = z.object({
  id: z.uuid(),
  name: nameSchema,
  componentId: z.uuid(),
  port: z.number().int().min(1).max(65535),
  protocol: z.enum(["tcp", "udp"]),
});

const connectionSchema = z.object({
  id: z.uuid(),
  sourceId: z.uuid(),
  endpointId: z.uuid(),
});

const networkSchema = z.object({
  endpoints: z.array(endpointSchema).max(30),
  connections: z.array(connectionSchema).max(60),
});

export type Network = z.output<typeof networkSchema>;

const volumeSchema = z.object({
  id: z.uuid(),
  name: nameSchema,
  sizeMib: z.number().int().min(1).max(1048576),
  mount: z
    .object({
      componentId: z.uuid(),
      path: z.string().startsWith("/").max(256),
      readOnly: z.boolean(),
    })
    .nullable(),
});

export type Volume = z.output<typeof volumeSchema>;

export const configurationSchema = z
  .object({
    name: nameSchema,
    description: z.string().max(2000),
    components: z.array(componentSchema).max(100),
    environments: z.array(environmentSchema).max(30),
    network: networkSchema.default({ endpoints: [], connections: [] }),
    volumes: z.array(volumeSchema).max(20).default([]),
  })
  .superRefine(({ components, environments, network }, context) => {
    const sources = new Set(components.filter(({ git }) => git).map(({ id }) => id));
    const tcp = new Set(
      network.endpoints.filter(({ protocol }) => protocol === "tcp").map(({ id }) => id),
    );
    const owners = new Map<string, string>();
    environments.forEach((environment, index) => {
      const pairs = new Set<string>();
      environment.routes.forEach((route, position) => {
        const path = ["environments", index, "routes", position];
        if (!tcp.has(route.endpointId))
          context.addIssue({ code: "custom", path, message: ENDPOINT });
        const pair = `${route.hostname}${route.path}`;
        if (pairs.has(pair))
          context.addIssue({
            code: "custom",
            path,
            message: "Each hostname and path pair must be unique in an environment",
          });
        pairs.add(pair);
        const owner = owners.get(route.hostname) ?? environment.id;
        if (owner !== environment.id)
          context.addIssue({
            code: "custom",
            path,
            message: "A hostname belongs to one environment only",
          });
        owners.set(route.hostname, owner);
      });
      const names = new Set<string>();
      const inputs = [
        ...environment.secretBindings.map((binding, position) => ({
          path: ["secretBindings", position],
          componentId: binding.componentId,
          name: binding.variable,
          build: binding.build,
          message: BINDING,
        })),
        ...environment.variables.map((variable, position) => ({
          path: ["variables", position],
          componentId: variable.componentId,
          name: variable.name,
          build: variable.build,
          message: VARIABLE,
        })),
      ];
      for (const input of inputs) {
        const path = ["environments", index, ...input.path];
        const key = `${input.componentId}/${input.name}`;
        if (names.has(key)) context.addIssue({ code: "custom", path, message: input.message });
        names.add(key);
        if (input.build && !sources.has(input.componentId))
          context.addIssue({ code: "custom", path, message: "Build variables need a Git source" });
      }
    });
  });

export const revisionSchema = z.object({
  applicationId: z.uuid(),
  number: z.number().int().positive(),
  authorId: z.string().nullable(),
  createdAt: z.iso.datetime({ offset: true }),
  configuration: configurationSchema,
});

export type Configuration = z.output<typeof configurationSchema>;
export type Revision = z.output<typeof revisionSchema>;
export type Component = z.output<typeof componentSchema>;
export type Environment = z.output<typeof environmentSchema>;

const operationPhaseSchema = z.enum(["resolving", "applying", "verifying", "succeeded", "failed"]);

export const environmentStateSchema = z.object({
  environmentId: z.uuid(),
  suspended: z.boolean(),
  operationId: z.uuid().nullable(),
  phase: operationPhaseSchema.nullable(),
  releaseId: z.uuid().nullable(),
});

export const releaseSummarySchema = z.object({
  id: z.uuid(),
  environmentId: z.uuid(),
  revision: z.number().int().positive(),
  images: z.array(z.string()),
  createdAt: z.iso.datetime({ offset: true }),
});

export type ReleaseSummary = z.output<typeof releaseSummarySchema>;
export type EnvironmentState = z.output<typeof environmentStateSchema>;

export const deploymentSchema = z.object({
  id: z.uuid(),
  environmentId: z.uuid(),
  revision: z.number().int().positive(),
  releaseId: z.uuid().nullable(),
  images: z.array(z.string()),
  phase: operationPhaseSchema,
  action: z.enum(["deploy", "suspend", "resume", "rollback"]).default("deploy"),
  error: z.string().nullable(),
  createdAt: z.iso.datetime({ offset: true }),
});

export const buildPhaseSchema = z.enum(["queued", "building", "ready", "failed"]);

export const buildSchema = z.object({
  id: z.string().regex(/^[0-9a-f]{64}$/),
  component: z.uuid().nullable(),
  repository: z.string(),
  commit: z.string(),
  phase: buildPhaseSchema,
  image: z.string().nullable(),
  // Absent when the build has no error or the reader is a member.
  error: z.string().nullable().default(null),
  startedAt: z.iso.datetime({ offset: true }).nullable(),
  finishedAt: z.iso.datetime({ offset: true }).nullable(),
});

export type Build = z.output<typeof buildSchema>;

export const logPageSchema = z.object({
  text: z.string(),
  nextOffset: z.number().int().nonnegative(),
  complete: z.boolean(),
});

const routeStateSchema = z.object({
  id: z.uuid(),
  endpointId: z.uuid(),
  hostname: z.string(),
  path: z.string(),
  status: z.enum(["waitingDns", "active"]),
  dnsStatus: domainStatusSchema,
  message: z.string().nullable(),
  checkedAt: z.iso.datetime({ offset: true }).nullable(),
  certificate: z.enum(["issued", "pending", "failed"]).nullable(),
  certificateMessage: z.string().nullable(),
  reachable: z.boolean().nullable(),
  reachableMessage: z.string().nullable(),
});

export const environmentRoutesSchema = z.array(
  z.object({ environmentId: z.uuid(), routes: z.array(routeStateSchema) }),
);

export type RouteState = z.output<typeof routeStateSchema>;
export type EnvironmentRoutes = z.output<typeof environmentRoutesSchema>;

export type LogPage = z.output<typeof logPageSchema>;
