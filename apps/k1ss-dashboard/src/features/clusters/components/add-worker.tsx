import { Button } from "@k1ss/components/button";
import { NativeSelect, NativeSelectOption } from "@k1ss/components/native-select";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import type { FormEvent } from "react";

import { RequestError } from "../../auth/components/forms";
import { useCheckSession, useIdentity } from "../../auth/hooks/identity";
import { formText } from "../../auth/hooks/validation";
import type { FleetNode } from "../../fleet/schemas";
import { clustersApi, clustersQuery } from "../api";

export function AddWorker({ clusterId, machines }: { clusterId: string; machines: FleetNode[] }) {
  const { session } = useIdentity();
  const checkSession = useCheckSession();
  const client = useQueryClient();
  const mutation = useMutation({
    mutationFn: (id: string) => clustersApi.addWorker(clusterId, id),
    onError: checkSession,
    onSuccess: () =>
      void client.invalidateQueries({ queryKey: clustersQuery(session.id).queryKey }),
  });

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const id = formText(new FormData(event.currentTarget), "nodeId");
    if (id) mutation.mutate(id);
  }

  return (
    <div className="grid gap-2">
      <form className="flex flex-wrap gap-2" onSubmit={submit}>
        <NativeSelect aria-label="Available worker" name="nodeId" defaultValue="" required>
          <NativeSelectOption value="" disabled>
            Select a machine
          </NativeSelectOption>
          {machines.map(({ id, name }) => (
            <NativeSelectOption key={id} value={id}>
              {name}
            </NativeSelectOption>
          ))}
        </NativeSelect>
        <Button type="submit" variant="outline" disabled={mutation.isPending}>
          Add worker
        </Button>
      </form>
      <RequestError error={mutation.error} />
    </div>
  );
}
