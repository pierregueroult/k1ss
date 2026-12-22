import { queryOptions } from "@tanstack/react-query";
import { z } from "zod";

import { request } from "../auth/api";
import { successSchema } from "../auth/schemas";
import { domainInputSchema, domainSchema, type DomainInput } from "./schemas";

/** Polls every 5 s while a domain waits for its first check, every 15 s otherwise. */
export const domainsQuery = (sessionId: string) =>
  queryOptions({
    queryKey: ["domains", sessionId],
    queryFn: ({ signal }) => request("/domains", z.array(domainSchema), { signal }),
    refetchInterval: (query) =>
      query.state.data?.some(({ checkedAt }) => checkedAt === null) ? 5000 : 15000,
  });

export const domainsApi = {
  create: (input: DomainInput) =>
    request("/domains", z.object({ id: z.uuid() }), {
      method: "POST",
      body: domainInputSchema.parse(input),
    }),
  check: (id: string) =>
    request(`/domains/${encodeURIComponent(id)}/check`, domainSchema, { method: "POST" }),
  remove: (id: string) =>
    request(`/domains/${encodeURIComponent(id)}`, successSchema, { method: "DELETE" }),
};
