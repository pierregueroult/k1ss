import { Button } from "@k1ss/components/button";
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
import { domainsApi, domainsQuery } from "../api";
import { domainInputSchema } from "../schemas";

type Cluster = { id: string; name: string };

export function AddDomainDialog({ clusters }: { clusters: Cluster[] }) {
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger render={<Button type="button" size="sm" />}>Add domain</DialogTrigger>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Add a domain</DialogTitle>
          <DialogDescription>
            The applications of the cluster can then serve its subdomains. k1ss lists the DNS
            records to publish once the domain is added.
          </DialogDescription>
        </DialogHeader>
        {open && <DomainForm clusters={clusters} onSaved={() => setOpen(false)} />}
      </DialogContent>
    </Dialog>
  );
}

function DomainForm({ clusters, onSaved }: { clusters: Cluster[]; onSaved: () => void }) {
  const { session } = useIdentity();
  const checkSession = useCheckSession();
  const client = useQueryClient();
  const id = useId();
  const { errors, validate } = useValidation();
  const mutation = useMutation({
    mutationFn: domainsApi.create,
    onError: checkSession,
    onSuccess: async () => {
      await client.invalidateQueries({ queryKey: domainsQuery(session.id).queryKey });
      onSaved();
    },
  });

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (mutation.isPending) return;
    mutation.reset();
    const form = new FormData(event.currentTarget);
    const input = validate(domainInputSchema, {
      name: formText(form, "name"),
      clusterId: formText(form, "clusterId"),
    });
    if (input) mutation.mutate(input);
  }

  return (
    <form noValidate onSubmit={submit}>
      <FieldGroup className="gap-4">
        <TextField
          label="Domain"
          name="name"
          placeholder="example.com"
          error={errors.name}
          autoComplete="off"
          spellCheck={false}
          required
        />
        <Field data-invalid={Boolean(errors.clusterId)}>
          <FieldLabel htmlFor={id}>Cluster</FieldLabel>
          <NativeSelect
            id={id}
            name="clusterId"
            className="w-full"
            defaultValue={clusters.length === 1 ? clusters[0]?.id : ""}
            aria-invalid={Boolean(errors.clusterId)}
            aria-describedby={errors.clusterId ? `${id}-error` : undefined}
          >
            <NativeSelectOption value="">Select a cluster</NativeSelectOption>
            {clusters.map((cluster) => (
              <NativeSelectOption key={cluster.id} value={cluster.id}>
                {cluster.name}
              </NativeSelectOption>
            ))}
          </NativeSelect>
          {errors.clusterId && <FieldError id={`${id}-error`}>{errors.clusterId}</FieldError>}
        </Field>
        <RequestError error={mutation.error} />
        <DialogFooter>
          <DialogClose render={<Button type="button" variant="outline" />}>Cancel</DialogClose>
          <Button type="submit" disabled={mutation.isPending}>
            {mutation.isPending ? "Adding…" : "Add domain"}
          </Button>
        </DialogFooter>
      </FieldGroup>
    </form>
  );
}
