import { Button } from "@k1ss/components/button";
import { Checkbox } from "@k1ss/components/checkbox";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@k1ss/components/dialog";
import { Field, FieldError, FieldGroup, FieldLabel } from "@k1ss/components/field";
import { NativeSelect, NativeSelectOption } from "@k1ss/components/native-select";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useId, useState } from "react";
import type { FormEvent } from "react";

import { RequestError, TextField } from "../../auth/components/forms";
import { useCheckSession, useIdentity } from "../../auth/hooks/identity";
import { formText, useValidation } from "../../auth/hooks/validation";
import type { FleetNode } from "../../fleet/schemas";
import { clustersApi, clustersQuery } from "../api";
import { createSchema } from "../schemas";

export function CreateCluster({ nodes, version }: { nodes: FleetNode[]; version: string }) {
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger render={<Button type="button" disabled={nodes.length === 0} />}>
        Create cluster
      </DialogTrigger>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Create a Standard cluster</DialogTitle>
          <DialogDescription>
            K3s {version} · One server with SQLite and an optional worker.
          </DialogDescription>
        </DialogHeader>
        {open && <ClusterForm nodes={nodes} onSaved={() => setOpen(false)} />}
      </DialogContent>
    </Dialog>
  );
}

function ClusterForm({ nodes, onSaved }: { nodes: FleetNode[]; onSaved: () => void }) {
  const id = useId();
  const { session } = useIdentity();
  const checkSession = useCheckSession();
  const { errors, validate } = useValidation();
  const client = useQueryClient();
  const [server, setServer] = useState("");
  const [worker, setWorker] = useState("");
  const serverNode = nodes.find(({ id }) => id === server);
  const workerNode = nodes.find(({ id }) => id === worker);
  const controller = "10.77.0.1";
  const workers = nodes.filter(
    ({ id, address }) =>
      id !== server && (serverNode?.address === controller || address === controller),
  );
  const mutation = useMutation({
    mutationFn: clustersApi.create,
    onError: checkSession,
    onSuccess: async () => {
      await client.invalidateQueries({ queryKey: clustersQuery(session.id).queryKey });
      onSaved();
    },
  });

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (mutation.isPending) return;
    const form = new FormData(event.currentTarget);
    const input = validate(createSchema, {
      name: formText(form, "name"),
      serverId: server,
      workerId: worker || undefined,
      dedicated: Boolean(worker) && form.has("dedicated"),
    });
    if (input) mutation.mutate(input);
  }

  return (
    <form noValidate onSubmit={submit}>
      <FieldGroup className="gap-4">
        <TextField name="name" label="Name" error={errors.name} required />
        <Field data-invalid={Boolean(errors.serverId)}>
          <FieldLabel htmlFor={`${id}-server`}>Server</FieldLabel>
          <NativeSelect
            id={`${id}-server`}
            value={server}
            onChange={(event) => {
              setServer(event.target.value);
              setWorker("");
            }}
            required
            aria-invalid={Boolean(errors.serverId)}
          >
            <NativeSelectOption value="" disabled>
              Select a machine
            </NativeSelectOption>
            {nodes.map(({ id, name, hostname }) => (
              <NativeSelectOption key={id} value={id}>
                {name} · {hostname}
              </NativeSelectOption>
            ))}
          </NativeSelect>
          {errors.serverId && <FieldError>{errors.serverId}</FieldError>}
        </Field>
        <Field>
          <FieldLabel htmlFor={`${id}-worker`}>Worker</FieldLabel>
          <NativeSelect
            id={`${id}-worker`}
            value={worker}
            onChange={(event) => setWorker(event.target.value)}
            disabled={!server}
          >
            <NativeSelectOption value="">No worker</NativeSelectOption>
            {workers.map(({ id, name, hostname }) => (
              <NativeSelectOption key={id} value={id}>
                {name} · {hostname}
              </NativeSelectOption>
            ))}
          </NativeSelect>
        </Field>
        {workerNode && (
          <Field orientation="horizontal" className="items-center gap-2">
            <Checkbox id={`${id}-dedicated`} name="dedicated" />
            <FieldLabel htmlFor={`${id}-dedicated`}>
              Dedicate the server to the control plane
            </FieldLabel>
          </Field>
        )}
        {serverNode && workerNode && serverNode.siteId !== workerNode.siteId && (
          <p className="text-muted-foreground text-sm">
            These machines are on different sites. Inter-site latency and connectivity can affect
            the cluster.
          </p>
        )}
        <RequestError error={mutation.error} />
        <DialogFooter>
          <DialogClose render={<Button type="button" variant="outline" />}>Cancel</DialogClose>
          <Button type="submit" disabled={mutation.isPending}>
            {mutation.isPending ? "Queuing…" : "Create cluster"}
          </Button>
        </DialogFooter>
      </FieldGroup>
    </form>
  );
}
