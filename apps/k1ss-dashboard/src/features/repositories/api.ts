import { queryOptions } from "@tanstack/react-query";
import { z } from "zod";

import { request } from "../auth/api";
import { successSchema } from "../auth/schemas";
import {
  accessSchema,
  branchSchema,
  issuedTokenSchema,
  repositorySchema,
  tokenSchema,
} from "./schemas";

export const repositoriesQuery = (sessionId: string) =>
  queryOptions({
    queryKey: ["repositories", sessionId],
    queryFn: ({ signal }) => request("/repositories", z.array(repositorySchema), { signal }),
    gcTime: 0,
    refetchInterval: 10_000,
  });

export const branchesQuery = (sessionId: string, name: string) =>
  queryOptions({
    queryKey: ["repositories", sessionId, "branches", name],
    queryFn: ({ signal }) =>
      request(`/repositories/${encodeURIComponent(name)}/branches`, z.array(branchSchema), {
        signal,
      }),
    gcTime: 0,
    refetchInterval: 10_000,
  });

export const tokensQuery = (sessionId: string) =>
  queryOptions({
    queryKey: ["repositories", sessionId, "tokens"],
    queryFn: ({ signal }) => request("/repositories/tokens", z.array(tokenSchema), { signal }),
    gcTime: 0,
  });

export const repositoryApi = {
  issue: (body: z.input<typeof accessSchema>) =>
    request("/repositories/tokens", issuedTokenSchema, {
      method: "POST",
      body: accessSchema.parse(body),
    }),
  revoke: (id: string) =>
    request(`/repositories/tokens/${encodeURIComponent(id)}`, successSchema, { method: "DELETE" }),
};
