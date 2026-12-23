import { z } from "zod";

export const nodeRoleSchema = z.enum(["controller", "relay", "gateway"]);
export const publicAddressSchema = z
  .object({ address: z.string(), source: z.enum(["observed", "override"]) })
  .nullable();
export const placementSchema = z.enum(["auto", "allow"]);
export const fleetSchema = z.object({ name: z.string() });
export const siteSchema = z.object({ id: z.uuid(), name: z.string() });
export const updateStateSchema = z
  .discriminatedUnion("state", [
    z.object({ state: z.literal("upToDate") }),
    z.object({ state: z.literal("updating") }),
    z.object({ state: z.literal("noRelease"), reason: z.string() }),
    z.object({ state: z.literal("failed"), reason: z.string() }),
  ])
  .nullable();

export const nodesSchema = z.array(
  z.object({
    id: z.uuid(),
    name: z.string(),
    hostname: z.string(),
    site: z.string(),
    siteId: z.uuid(),
    address: z.ipv4().nullable(),
    publicIpv4: publicAddressSchema,
    publicIpv6: publicAddressSchema,
    applicationPlacement: placementSchema,
    version: z.string().nullable(),
    architecture: z.string().nullable(),
    updateState: updateStateSchema,
    roles: z.array(nodeRoleSchema),
    revoked: z.boolean(),
  }),
);

export const inventorySchema = z.object({
  fleet: fleetSchema,
  sites: z.array(siteSchema),
  nodes: nodesSchema,
  enrollmentAvailable: z.boolean(),
  controllerVersion: z.string(),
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

const optionalAddress = (schema: z.ZodString | z.ZodIPv4 | z.ZodIPv6) =>
  z
    .string()
    .trim()
    .transform((value) => (value === "" ? null : value))
    .pipe(schema.nullable());

export const publicAddressesInputSchema = z.object({
  ipv4: optionalAddress(z.ipv4({ error: "Enter a valid IPv4 address." })),
  ipv6: optionalAddress(z.ipv6({ error: "Enter a valid IPv6 address." })),
});

export type PublicAddressesInput = z.output<typeof publicAddressesInputSchema>;
export type FleetNode = z.infer<typeof nodesSchema>[number];
export type FleetSite = z.infer<typeof siteSchema>;

export const nodeRoleLabels: Record<z.infer<typeof nodeRoleSchema>, string> = {
  controller: "Controller",
  relay: "Relay",
  gateway: "Public entry",
};
