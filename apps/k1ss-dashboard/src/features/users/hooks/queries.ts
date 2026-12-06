import { useQueryClient } from "@tanstack/react-query";

import { useIdentity } from "../../auth/hooks/identity";
import { usersQuery } from "../api";

export function useRefreshUsers() {
  const client = useQueryClient();
  const { session } = useIdentity();
  return () => client.invalidateQueries({ queryKey: usersQuery(session.id).queryKey });
}
