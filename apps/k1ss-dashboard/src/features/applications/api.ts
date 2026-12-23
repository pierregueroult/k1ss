import { queryOptions } from "@tanstack/react-query";
import { z } from "zod";

import { request } from "../auth/api";
import { successSchema } from "../auth/schemas";
import {
  buildSchema,
  configurationSchema,
  logPageSchema,
  deploymentSchema,
  environmentRoutesSchema,
  environmentStateSchema,
  revisionSchema,
  releaseSummarySchema,
  nameSchema,
  secretSchema,
  type Configuration,
  type Revision,
} from "./schemas";

export const applicationsQuery = (sessionId: string) =>
  queryOptions({
    queryKey: ["applications", sessionId],
    queryFn: ({ signal }) => request("/applications", z.array(revisionSchema), { signal }),
  });

export const revisionsQuery = (sessionId: string, id: string) =>
  queryOptions({
    queryKey: [...applicationsQuery(sessionId).queryKey, id, "revisions"],
    queryFn: ({ signal }) =>
      request(`/applications/${id}/revisions`, z.array(revisionSchema), { signal }),
    enabled: Boolean(id),
  });

export const deploymentsQuery = (sessionId: string, id: string) =>
  queryOptions({
    queryKey: [...applicationsQuery(sessionId).queryKey, id, "deployments"],
    queryFn: ({ signal }) =>
      request(`/applications/${id}/deployments`, z.array(deploymentSchema), { signal }),
    enabled: Boolean(id),
    refetchInterval: 3000,
  });

const layoutSchema = z.object({
  generation: z.number().int().min(0),
  positions: z.record(
    z.string(),
    z.object({ x: z.number().min(-100000).max(100000), y: z.number().min(-100000).max(100000) }),
  ),
});

export type ApplicationLayout = z.output<typeof layoutSchema>;

export const layoutQuery = (sessionId: string, id: string) =>
  queryOptions({
    queryKey: [...applicationsQuery(sessionId).queryKey, id, "layout"],
    queryFn: ({ signal }) => request(`/applications/${id}/layout`, layoutSchema, { signal }),
  });

/**
 * Polls every 2 s while a build is queued or running, or while `watch` says one
 * may start; slowly otherwise, since the controller also queues builds itself.
 */
export const buildsQuery = (sessionId: string, id: string, watch = false) =>
  queryOptions({
    queryKey: [...applicationsQuery(sessionId).queryKey, id, "builds"],
    queryFn: ({ signal }) =>
      request(`/applications/${id}/builds`, z.array(buildSchema), { signal }),
    enabled: Boolean(id),
    refetchInterval: (query) =>
      watch || query.state.data?.some(({ phase }) => phase === "queued" || phase === "building")
        ? 2000
        : 15000,
  });

export const buildsApi = {
  log: (id: string, buildId: string, offset: number, signal?: AbortSignal) =>
    request(
      `/applications/${id}/builds/${encodeURIComponent(buildId)}/log?offset=${offset}`,
      logPageSchema,
      { signal },
    ),
  retry: (id: string, buildId: string) =>
    request(
      `/applications/${id}/builds/${encodeURIComponent(buildId)}/retry`,
      z.object({ id: z.string() }),
      { method: "POST" },
    ),
};

export const releasesQuery = (sessionId: string, id: string) =>
  queryOptions({
    queryKey: [...applicationsQuery(sessionId).queryKey, id, "releases"],
    queryFn: ({ signal }) =>
      request(`/applications/${id}/releases`, z.array(releaseSummarySchema), { signal }),
    enabled: Boolean(id),
    refetchInterval: 3000,
  });

export const environmentStatesQuery = (sessionId: string, id: string) =>
  queryOptions({
    queryKey: [...applicationsQuery(sessionId).queryKey, id, "environments"],
    queryFn: ({ signal }) =>
      request(`/applications/${id}/environments`, z.array(environmentStateSchema), { signal }),
    enabled: Boolean(id),
    refetchInterval: 3000,
  });

/** Whether `queryKey` is the routes query of an application of the session. */
export function isRoutesQuery(sessionId: string, queryKey: readonly unknown[]) {
  const [scope, session, , kind] = queryKey;
  return (
    scope === applicationsQuery(sessionId).queryKey[0] && session === sessionId && kind === "routes"
  );
}

/**
 * Polls every 15 s while a route is not active and reachable: DNS checks,
 * certificates and probes move on their own.
 */
export const routesQuery = (sessionId: string, id: string) =>
  queryOptions({
    queryKey: [...applicationsQuery(sessionId).queryKey, id, "routes"],
    queryFn: ({ signal }) =>
      request(`/applications/${id}/routes`, environmentRoutesSchema, { signal }),
    enabled: Boolean(id),
    refetchInterval: (query) =>
      query.state.data?.some(({ routes }) =>
        routes.some(({ status, reachable }) => status !== "active" || reachable !== true),
      )
        ? 15000
        : false,
  });

export const secretsQuery = (sessionId: string, id: string, enabled: boolean) =>
  queryOptions({
    queryKey: [...applicationsQuery(sessionId).queryKey, id, "secrets"],
    queryFn: ({ signal }) =>
      request(`/applications/${id}/secrets`, z.array(secretSchema), { signal }),
    enabled: Boolean(id) && enabled,
  });

const secretValue = z
  .string()
  .refine(
    (value) =>
      value.length > 0 && !value.includes("\0") && new TextEncoder().encode(value).length <= 2048,
    "Use 1 to 2048 bytes for the secret value.",
  );

export const secretsApi = {
  create: (id: string, name: string, environmentId: string | null, value: string) =>
    request(`/applications/${id}/secrets`, secretSchema, {
      method: "POST",
      body: z
        .object({ name: nameSchema, environmentId: z.uuid().nullable(), value: secretValue })
        .parse({ name, environmentId, value }),
    }),
  rotate: (id: string, secretId: string, version: number, value: string) =>
    request(`/applications/${id}/secrets/${secretId}`, secretSchema, {
      method: "PATCH",
      body: z
        .object({ version: z.number().int().positive(), value: secretValue })
        .parse({ version, value }),
    }),
};

/** A draft refused by the client-side rules, before any request. */
export class ConfigurationError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ConfigurationError";
  }
}

export const applicationsApi = {
  saveLayout: (id: string, layout: ApplicationLayout) =>
    request(`/applications/${id}/layout`, layoutSchema, {
      method: "PATCH",
      body: layoutSchema.parse(layout),
    }),
  restoreRelease: (
    applicationId: string,
    environmentId: string,
    releaseId: string,
    expectedOperationId: string,
  ) =>
    request(
      `/applications/${applicationId}/environments/${environmentId}/releases/${releaseId}/restore`,
      z.object({ id: z.uuid() }),
      { method: "POST", body: { expectedOperationId } },
    ),
  changeState: (id: string, environmentId: string, suspended: boolean) =>
    request(`/applications/${id}/environments/${environmentId}/state`, z.object({ id: z.uuid() }), {
      method: "POST",
      body: { suspended },
    }),
  retry: (id: string, environmentId: string, operationId: string) =>
    request(
      `/applications/${id}/environments/${environmentId}/operations/${operationId}/retry`,
      z.object({ id: z.uuid() }),
      {
        method: "POST",
      },
    ),
  deploy: (revision: Revision, environmentId: string) =>
    request(
      `/applications/${revision.applicationId}/environments/${environmentId}/deploy`,
      z.object({ id: z.uuid() }),
      { method: "POST", body: { generation: revision.number } },
    ),
  save: (draft: Configuration, revision?: Revision) => {
    const parsed = configurationSchema.safeParse(draft);
    if (!parsed.success)
      return Promise.reject(
        new ConfigurationError(parsed.error.issues[0]?.message ?? "Check the configuration."),
      );
    const configuration = parsed.data;
    return revision
      ? request(`/applications/${revision.applicationId}`, revisionSchema, {
          method: "PATCH",
          body: { generation: revision.number, configuration },
        })
      : request("/applications", revisionSchema, { method: "POST", body: configuration });
  },
  remove: (revision: Revision) =>
    request(`/applications/${revision.applicationId}`, successSchema, {
      method: "DELETE",
      body: { generation: revision.number },
    }),
};
