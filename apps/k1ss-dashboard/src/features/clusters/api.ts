import { queryOptions } from "@tanstack/react-query";
import { z } from "zod";

import { request } from "../auth/api";
import { successSchema } from "../auth/schemas";
import {
  createSchema,
  deleteClusterSchema,
  namespaceSchema,
  overviewSchema,
  workerSchema,
} from "./schemas";

export const clustersQuery = (sessionId: string) =>
  queryOptions({
    queryKey: ["clusters", sessionId],
    queryFn: ({ signal }) => request("/clusters", overviewSchema, { signal }),
    gcTime: 0,
    refetchInterval: 3000,
  });

export const clustersApi = {
  create: (body: z.input<typeof createSchema>) =>
    request("/clusters", z.object({ id: z.uuid() }), {
      method: "POST",
      body: createSchema.parse(body),
    }),
  namespace: (id: string, body: z.input<typeof namespaceSchema>) =>
    request(`/clusters/${encodeURIComponent(id)}/namespaces`, successSchema, {
      method: "POST",
      body: namespaceSchema.parse(body),
    }),
  addWorker: (id: string, nodeId: string) =>
    request(`/clusters/${encodeURIComponent(id)}/workers`, successSchema, {
      method: "POST",
      body: workerSchema.parse({ nodeId }),
    }),
  export: (id: string) =>
    request(
      `/clusters/${encodeURIComponent(id)}/kubeconfig`,
      z.object({ kubeconfig: z.string().min(1) }),
      { method: "POST" },
    ),
  removeWorker: (id: string, nodeId: string, allowEmptyDir: boolean) =>
    request(
      `/clusters/${encodeURIComponent(id)}/workers/${encodeURIComponent(nodeId)}/remove`,
      successSchema,
      { method: "POST", body: { allowEmptyDir } },
    ),
  maintainNode: (
    id: string,
    nodeId: string,
    action: "cordon" | "uncordon" | "drain",
    allowEmptyDir: boolean,
  ) =>
    request(
      `/clusters/${encodeURIComponent(id)}/nodes/${encodeURIComponent(nodeId)}/maintenance`,
      successSchema,
      { method: "POST", body: { action, allowEmptyDir } },
    ),
  deleteCluster: (id: string, body: z.input<typeof deleteClusterSchema>) =>
    request(`/clusters/${encodeURIComponent(id)}/delete`, successSchema, {
      method: "POST",
      body: deleteClusterSchema.parse(body),
    }),
  retry: (id: string) =>
    request(`/clusters/${encodeURIComponent(id)}/retry`, successSchema, { method: "POST" }),
};
