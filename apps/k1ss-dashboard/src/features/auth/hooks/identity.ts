import { useQueryClient } from "@tanstack/react-query";
import { createContext, useCallback, useContext } from "react";

import { identityQuery, isUnauthorized, sessionsKey } from "../api";
import type { Identity } from "../schemas";

export const IdentityContext = createContext<Identity | null>(null);

export function useIdentity() {
  const identity = useContext(IdentityContext);
  if (!identity) throw new Error("An active session is required.");
  return identity;
}

export function useEndSession() {
  const client = useQueryClient();
  return useCallback(async () => {
    await client.cancelQueries({ queryKey: identityQuery.queryKey });
    client.setQueryData(identityQuery.queryKey, null);
    client.removeQueries({ queryKey: sessionsKey });
  }, [client]);
}

export function useCheckSession() {
  const client = useQueryClient();
  return (error: Error) => {
    if (isUnauthorized(error)) void client.invalidateQueries({ queryKey: identityQuery.queryKey });
  };
}
