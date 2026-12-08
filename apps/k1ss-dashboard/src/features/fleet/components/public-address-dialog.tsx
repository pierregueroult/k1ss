import { Button } from "@k1ss/components/button";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@k1ss/components/dialog";
import { FieldGroup } from "@k1ss/components/field";
import type { FormEvent } from "react";

import { RequestError, TextField } from "../../auth/components/forms";
import { formText, useValidation } from "../../auth/hooks/validation";
import { fleetApi } from "../api";
import { useFleetMutation } from "../hooks/mutation";
import { publicAddressesInputSchema } from "../schemas";
import type { FleetNode } from "../schemas";

function overrideOf(address: FleetNode["publicIpv4"]) {
  return address?.source === "override" ? address.address : "";
}

export function PublicAddressDialog({
  node,
  open,
  onOpenChange,
}: {
  node: FleetNode;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Public address of {node.name}</DialogTitle>
          <DialogDescription>
            Override the detected public address. Leave a field empty to use the detected one.
          </DialogDescription>
        </DialogHeader>
        {open && <PublicAddressForm node={node} onSaved={() => onOpenChange(false)} />}
      </DialogContent>
    </Dialog>
  );
}

function PublicAddressForm({ node, onSaved }: { node: FleetNode; onSaved: () => void }) {
  const { errors, validate } = useValidation();
  const mutation = useFleetMutation(
    (body: Parameters<typeof fleetApi.setPublicAddresses>[1]) =>
      fleetApi.setPublicAddresses(node.id, body),
    onSaved,
  );

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (mutation.isPending) return;
    mutation.reset();
    const form = new FormData(event.currentTarget);
    const input = validate(publicAddressesInputSchema, {
      ipv4: formText(form, "ipv4"),
      ipv6: formText(form, "ipv6"),
    });
    if (input) mutation.mutate(input);
  }

  return (
    <form noValidate onSubmit={submit}>
      <FieldGroup className="gap-4">
        <TextField
          label="Public IPv4"
          name="ipv4"
          defaultValue={overrideOf(node.publicIpv4)}
          placeholder={node.publicIpv4?.address}
          error={errors.ipv4}
          autoComplete="off"
        />
        <TextField
          label="Public IPv6"
          name="ipv6"
          defaultValue={overrideOf(node.publicIpv6)}
          placeholder={node.publicIpv6?.address}
          error={errors.ipv6}
          autoComplete="off"
        />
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
