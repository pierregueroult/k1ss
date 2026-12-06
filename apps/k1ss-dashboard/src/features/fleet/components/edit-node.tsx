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
import { FieldGroup } from "@k1ss/components/field";
import { useState } from "react";
import type { FormEvent } from "react";

import { RequestError, TextField } from "../../auth/components/forms";
import { formText, useValidation } from "../../auth/hooks/validation";
import { fleetApi } from "../api";
import { useFleetMutation } from "../hooks/mutation";
import { nodeInputSchema } from "../schemas";
import type { FleetNode, FleetSite } from "../schemas";
import { SiteField } from "./site-field";

export function EditNode({ node, sites }: { node: FleetNode; sites: FleetSite[] }) {
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger
        render={<Button type="button" variant="ghost" size="sm" aria-label={`Edit ${node.name}`} />}
      >
        Edit
      </DialogTrigger>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Edit {node.name}</DialogTitle>
          <DialogDescription>Rename this machine or move it to another site.</DialogDescription>
        </DialogHeader>
        {open && <EditNodeForm node={node} sites={sites} onSaved={() => setOpen(false)} />}
      </DialogContent>
    </Dialog>
  );
}

function EditNodeForm({
  node,
  sites,
  onSaved,
}: {
  node: FleetNode;
  sites: FleetSite[];
  onSaved: () => void;
}) {
  const { errors, validate } = useValidation();
  const mutation = useFleetMutation(
    (body: Parameters<typeof fleetApi.updateNode>[1]) => fleetApi.updateNode(node.id, body),
    onSaved,
  );

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (mutation.isPending) return;
    mutation.reset();
    const form = new FormData(event.currentTarget);
    const input = validate(nodeInputSchema, {
      name: formText(form, "name"),
      siteId: formText(form, "siteId"),
    });
    if (input) mutation.mutate(input);
  }

  return (
    <form noValidate onSubmit={submit}>
      <FieldGroup className="gap-4">
        <TextField label="Name" name="name" defaultValue={node.name} error={errors.name} required />
        <SiteField sites={sites} initial={node.siteId} error={errors.siteId} />
        <RequestError error={mutation.error} />
        <DialogFooter>
          <DialogClose render={<Button type="button" variant="outline" />}>Cancel</DialogClose>
          <Button type="submit" disabled={mutation.isPending}>
            {mutation.isPending ? "Saving…" : "Save"}
          </Button>
        </DialogFooter>
      </FieldGroup>
    </form>
  );
}
