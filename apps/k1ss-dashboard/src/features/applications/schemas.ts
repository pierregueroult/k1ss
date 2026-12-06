import { z } from "zod";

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

const bindingSchema = z.object({
  componentId: z.uuid(),
  variable: z.string().regex(/^[A-Za-z_][A-Za-z_0-9]{0,127}$/),
  secretId: z.uuid(),
});

export const secretSchema = z.object({
  id: z.uuid(),
  name: nameSchema,
  environmentId: z.uuid().nullable(),
  version: z.number().int().positive(),
  updatedAt: z.iso.datetime({ offset: true }),
});

export type Secret = z.output<typeof secretSchema>;

const environmentSchema = z.object({
  id: z.uuid(),
  name: nameSchema,
  clusterId: z.uuid(),
  namespace: z.string().max(63),
  overrides: z.record(z.uuid(), overrideSchema),
  secretBindings: z.array(bindingSchema).max(16).default([]),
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

export const configurationSchema = z.object({
  name: nameSchema,
  description: z.string().max(2000),
  components: z.array(componentSchema).max(100),
  environments: z.array(environmentSchema).max(30),
  network: networkSchema.default({ endpoints: [], connections: [] }),
  volumes: z.array(volumeSchema).max(20).default([]),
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
