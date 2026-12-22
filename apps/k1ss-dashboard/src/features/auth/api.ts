import { queryOptions } from "@tanstack/react-query";
import { z } from "zod";

import {
  changePasswordSchema,
  errorSchema,
  identitySchema,
  revokeSessionSchema,
  sessionSchema,
  signInSchema,
  successSchema,
  updateUserSchema,
  userSchema,
} from "./schemas";

export class ApiError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.name = "ApiError";
    this.status = status;
  }
}

export async function request<Schema extends z.ZodType>(
  path: string,
  schema: Schema,
  options: {
    method?: "POST" | "PUT" | "PATCH" | "DELETE";
    body?: unknown;
    signal?: AbortSignal;
  } = {},
): Promise<z.output<Schema>> {
  const { method, body, signal } = options;
  const headers = new Headers({ Accept: "application/json" });
  if (body !== undefined) headers.set("Content-Type", "application/json");

  const response = await fetch(`/api${path}`, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    signal,
    credentials: "same-origin",
    cache: "no-store",
  });
  const json: unknown = await response.json().catch(() => undefined);

  if (!response.ok) {
    const error = errorSchema.safeParse(json);
    throw new ApiError(
      response.status,
      error.success ? error.data.message : `Request failed (${response.status}).`,
    );
  }

  const parsed = schema.safeParse(json);
  if (!parsed.success) throw new Error("The server returned an unexpected response.");
  return parsed.data;
}

export const identityQuery = queryOptions({
  queryKey: ["auth", "identity"],
  queryFn: ({ signal }) => request("/auth/get-session", identitySchema.nullable(), { signal }),
  staleTime: 15_000,
});

export const sessionsKey = ["auth", "sessions"] as const;
export const sessionsQuery = (sessionId: string) =>
  queryOptions({
    queryKey: [...sessionsKey, sessionId],
    queryFn: ({ signal }) => request("/auth/list-sessions", z.array(sessionSchema), { signal }),
  });

export const authApi = {
  signIn: (body: z.input<typeof signInSchema>) =>
    request("/auth/sign-in/email", identitySchema, {
      method: "POST",
      body: signInSchema.parse(body),
    }),
  signOut: () => request("/auth/sign-out", successSchema, { method: "POST" }),
  updateUser: (body: z.input<typeof updateUserSchema>) =>
    request("/auth/update-user", userSchema, {
      method: "POST",
      body: updateUserSchema.parse(body),
    }),
  changePassword: (body: z.input<typeof changePasswordSchema>) =>
    request("/auth/change-password", successSchema, {
      method: "POST",
      body: changePasswordSchema.parse(body),
    }),
  revokeSession: (body: z.input<typeof revokeSessionSchema>) =>
    request("/auth/revoke-session", successSchema, {
      method: "POST",
      body: revokeSessionSchema.parse(body),
    }),
  revokeOtherSessions: () =>
    request("/auth/revoke-other-sessions", successSchema, { method: "POST" }),
  revokeAllSessions: () => request("/auth/revoke-sessions", successSchema, { method: "POST" }),
};

export function retryQuery(attempt: number, error: Error) {
  return attempt < 1 && (!(error instanceof ApiError) || error.status >= 500);
}

export function isUnauthorized(error: Error | null) {
  return error instanceof ApiError && error.status === 401;
}

export function errorMessage(error: Error) {
  return error instanceof TypeError ? "Could not reach k1ss. Try again." : error.message;
}
