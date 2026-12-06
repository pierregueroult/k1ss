import { useMutation, useQueryClient } from "@tanstack/react-query";

import { useCheckSession, useIdentity } from "../../auth/hooks/identity";
import { inventoryQuery } from "../api";

export function useFleetMutation<Input, Output>(
  mutationFn: (input: Input) => Promise<Output>,
  onSaved: () => void,
) {
  const { session } = useIdentity();
  const checkSession = useCheckSession();
  const client = useQueryClient();

  return useMutation({
    mutationFn,
    onError: checkSession,
    onSuccess: async () => {
      await client.invalidateQueries({ queryKey: inventoryQuery(session.id).queryKey });
      onSaved();
    },
  });
}
