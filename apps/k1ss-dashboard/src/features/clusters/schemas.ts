import { z } from "zod";

export const phaseSchema = z.enum(["queued", "provisioning", "installed", "failed"]);
const resourcesSchema = z.object({
  cpu: z.string().nullable(),
  memory: z.string().nullable(),
  pods: z.string().nullable(),
});

const inventorySchema = z.object({
  apiReady: z.boolean(),
  metricsAvailable: z.boolean(),
  events: z
    .array(
      z.object({
        id: z.string(),
        namespace: z.string(),
        kind: z.string(),
        object: z.string(),
        reason: z.string(),
        message: z.string(),
        lastSeen: z.iso.datetime({ offset: true }),
        count: z.number().int().nonnegative(),
      }),
    )
    .nullish(),
  podMetrics: z
    .array(
      z.object({
        namespace: z.string(),
        name: z.string(),
        cpuMillicores: z.number().nonnegative(),
        memoryBytes: z.number().nonnegative(),
      }),
    )
    .nullable(),
  nodes: z.array(
    z.object({
      name: z.string(),
      version: z.string(),
      address: z.ipv4().nullable(),
      ready: z.boolean(),
      unschedulable: z.boolean(),
      reserved: z.boolean().optional(),
      capacity: resourcesSchema,
      allocatable: resourcesSchema,
      usage: z.object({ cpu: z.string(), memory: z.string() }).nullable(),
    }),
  ),
  namespaces: z.array(z.object({ name: z.string(), uid: z.uuid(), phase: z.string() })).nullable(),
});

export const maintenanceActionSchema = z.enum(["cordon", "drain", "uncordon"]);

const deletionModeSchema = z.enum(["preserve", "destroy"]);
export const deleteClusterSchema = z.object({ name: z.string().min(1), mode: deletionModeSchema });

export const summarySchema = z.object({
  id: z.uuid(),
  name: z.string(),
  version: z.string(),
  reservation: z.object({ active: z.boolean(), reason: z.literal("noWorker").nullable() }),
  builder: z
    .object({ phase: z.enum(["ready", "pending", "noWorker"]), node: z.string().nullable() })
    .default({ phase: "pending", node: null }),
  podCidr: z.string(),
  serviceCidr: z.string(),
  deletionMode: deletionModeSchema.nullish(),
  inventory: inventorySchema.nullable(),
  observedAt: z.number().int().nullable(),
  inventoryFresh: z.boolean(),
  workerRemovals: z.array(
    z.object({
      nodeId: z.uuid(),
      stage: z.enum(["drain", "stop", "forget"]),
      action: z.union([z.literal("remove"), maintenanceActionSchema]).default("remove"),
      error: z.string().nullable(),
    }),
  ),
  namespaceOperations: z.array(
    z.object({
      id: z.uuid(),
      name: z.string(),
      action: z.enum(["create", "delete"]),
      phase: z.enum(["pending", "succeeded", "failed"]),
    }),
  ),
  nodes: z.array(
    z.object({
      id: z.uuid(),
      name: z.string(),
      role: z.enum(["server", "worker"]),
      phase: phaseSchema,
      ready: z.boolean(),
      deletionState: z.enum(["done", "failed"]).nullish(),
      error: z.string().nullable(),
    }),
  ),
});

export const overviewSchema = z.object({
  version: z.string(),
  provisioningAvailable: z.boolean(),
  clusters: z.array(summarySchema),
});

export const createSchema = z.object({
  name: z.string().trim().min(1, "Enter a cluster name.").max(100),
  serverId: z.uuid({ error: "Select a server." }),
  workerId: z.uuid().optional(),
  dedicated: z.boolean(),
});

export type Summary = z.infer<typeof summarySchema>;

export const namespaceSchema = z.object({
  name: z.string().regex(/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/, "Enter a lowercase DNS label."),
  uid: z.uuid().optional(),
});

export const workerSchema = z.object({ nodeId: z.uuid() });
