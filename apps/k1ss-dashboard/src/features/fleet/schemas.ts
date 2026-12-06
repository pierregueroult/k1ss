import { z } from "zod";

export const nodeRoleSchema = z.enum(["controller", "relay", "gateway"]);
export const fleetSchema = z.object({ name: z.string() });
export const siteSchema = z.object({ id: z.uuid(), name: z.string() });

export const nodesSchema = z.array(
  z.object({
    id: z.uuid(),
    name: z.string(),
    hostname: z.string(),
    site: z.string(),
    siteId: z.uuid(),
    address: z.ipv4().nullable(),
    roles: z.array(nodeRoleSchema),
    revoked: z.boolean(),
  }),
);

export const inventorySchema = z.object({
  fleet: fleetSchema,
  sites: z.array(siteSchema),
  nodes: nodesSchema,
  enrollmentAvailable: z.boolean(),
});

export const nameInputSchema = z.object({
  name: z.string().trim().min(1, "Enter a name.").max(100, "Use 100 characters or fewer."),
});

export const siteInputSchema = z.object({ siteId: z.uuid({ error: "Select a site." }) });
export const nodeInputSchema = nameInputSchema.extend(siteInputSchema.shape);
export const tokenSchema = z.object({
  token: z.string().regex(/^[A-Za-z0-9_-]{43}$/),
  expiresAt: z.number().int().positive(),
});

export type FleetNode = z.infer<typeof nodesSchema>[number];
export type FleetSite = z.infer<typeof siteSchema>;

export const nodeRoleLabels: Record<z.infer<typeof nodeRoleSchema>, string> = {
  controller: "Controller",
  relay: "Relay",
  gateway: "Gateway",
};
