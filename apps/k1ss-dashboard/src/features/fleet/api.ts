import { queryOptions } from "@tanstack/react-query";
import type { z } from "zod";

import { request } from "../auth/api";
import { successSchema } from "../auth/schemas";
import {
  fleetSchema,
  inventorySchema,
  nameInputSchema,
  nodeInputSchema,
  placementSchema,
  siteInputSchema,
  siteSchema,
  tokenSchema,
} from "./schemas";
import type { PublicAddressesInput } from "./schemas";

type NameInput = z.input<typeof nameInputSchema>;
type NodeInput = z.input<typeof nodeInputSchema>;
type SiteInput = z.input<typeof siteInputSchema>;

export const inventoryQuery = (sessionId: string) =>
  queryOptions({
    queryKey: ["fleet", "inventory", sessionId],
    queryFn: ({ signal }) => request("/fleet", inventorySchema, { signal }),
    gcTime: 0,
    refetchInterval: 15_000,
  });

export const fleetApi = {
  rename: (body: NameInput) =>
    request("/fleet", fleetSchema, { method: "PATCH", body: nameInputSchema.parse(body) }),
  createSite: (body: NameInput) =>
    request("/fleet/sites", siteSchema, { method: "POST", body: nameInputSchema.parse(body) }),
  renameSite: (id: string, body: NameInput) =>
    request(`/fleet/sites/${encodeURIComponent(id)}`, siteSchema, {
      method: "PATCH",
      body: nameInputSchema.parse(body),
    }),
  deleteSite: (id: string) =>
    request(`/fleet/sites/${encodeURIComponent(id)}`, successSchema, { method: "DELETE" }),
  updateNode: (id: string, body: NodeInput) =>
    request(`/fleet/nodes/${encodeURIComponent(id)}`, successSchema, {
      method: "PATCH",
      body: nodeInputSchema.parse(body),
    }),
  revokeNode: (id: string) =>
    request(`/fleet/nodes/${encodeURIComponent(id)}/revoke`, successSchema, { method: "POST" }),
  setGatewayRole: (id: string, enabled: boolean) =>
    request(`/fleet/nodes/${encodeURIComponent(id)}/roles/gateway`, successSchema, {
      method: enabled ? "PUT" : "DELETE",
    }),
  setPlacement: (id: string, placement: z.infer<typeof placementSchema>) =>
    request(`/fleet/nodes/${encodeURIComponent(id)}/placement`, successSchema, {
      method: "PATCH",
      body: { placement: placementSchema.parse(placement) },
    }),
  setPublicAddresses: (id: string, body: PublicAddressesInput) =>
    request(`/fleet/nodes/${encodeURIComponent(id)}/public-addresses`, successSchema, {
      method: "PATCH",
      body,
    }),
  issueToken: (body: SiteInput) =>
    request("/fleet/enrollment-tokens", tokenSchema, {
      method: "POST",
      body: siteInputSchema.parse(body),
    }),
};
