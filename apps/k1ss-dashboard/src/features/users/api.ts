import { queryOptions } from "@tanstack/react-query";
import { z } from "zod";

import { request } from "../auth/api";
import { createUserSchema, managedUserSchema, successSchema, userSchema } from "../auth/schemas";

export const usersQuery = (sessionId: string) =>
  queryOptions({
    queryKey: ["users", sessionId],
    queryFn: ({ signal }) => request("/users", z.array(userSchema), { signal }),
    gcTime: 0,
  });

export const usersApi = {
  create: (body: z.input<typeof createUserSchema>) =>
    request("/users", userSchema, { method: "POST", body: createUserSchema.parse(body) }),
  update: (id: string, body: z.input<typeof managedUserSchema>) =>
    request(`/users/${encodeURIComponent(id)}`, userSchema, {
      method: "PATCH",
      body: managedUserSchema.parse(body),
    }),
  delete: (id: string) =>
    request(`/users/${encodeURIComponent(id)}`, successSchema, { method: "DELETE" }),
};
