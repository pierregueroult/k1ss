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
import { useMutation } from "@tanstack/react-query";
import { useState } from "react";
import type { FormEvent } from "react";

import { RequestError, TextField } from "../../auth/components/forms";
import { useCheckSession } from "../../auth/hooks/identity";
import { formText, useValidation } from "../../auth/hooks/validation";
import { fleetApi } from "../api";
import { siteInputSchema } from "../schemas";
import type { FleetSite } from "../schemas";
import { SiteField } from "./site-field";

export function EnrollmentDialog({ sites }: { sites: FleetSite[] }) {
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger render={<Button type="button" size="sm" />}>Enroll machine</DialogTrigger>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Enroll a machine</DialogTitle>
          <DialogDescription>Generate a single-use token for the selected site.</DialogDescription>
        </DialogHeader>
        {open && <EnrollmentForm sites={sites} />}
      </DialogContent>
    </Dialog>
  );
}

function EnrollmentForm({ sites }: { sites: FleetSite[] }) {
  const { errors, validate } = useValidation();
  const checkSession = useCheckSession();
  const [copyStatus, setCopyStatus] = useState("");
  const mutation = useMutation({
    mutationFn: fleetApi.issueToken,
    onError: checkSession,
    gcTime: 0,
  });

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (mutation.isPending) return;
    mutation.reset();
    const input = validate(siteInputSchema, {
      siteId: formText(new FormData(event.currentTarget), "siteId"),
    });
    if (input) mutation.mutate(input);
  }

  if (mutation.data) {
    const { token, expiresAt } = mutation.data;
    async function copy() {
      try {
        await navigator.clipboard.writeText(token);
        setCopyStatus("Token copied.");
      } catch {
        setCopyStatus("Select and copy the token from the field above.");
      }
    }
    return (
      <div className="grid gap-4">
        <p className="text-muted-foreground text-sm">
          On the new machine, run the command below with your Controller URL. Paste this token when
          prompted. It expires at{" "}
          {new Date(expiresAt * 1000).toLocaleTimeString([], {
            hour: "numeric",
            minute: "2-digit",
          })}
          .
        </p>
        <pre className="bg-muted overflow-x-auto rounded-lg p-3 text-xs">
          <code>
            {
              'k1ss agent join --controller https://controller.example.com --name "My machine" --hostname "$(hostname)"'
            }
          </code>
        </pre>
        <TextField
          name="token"
          label="Enrollment token"
          value={token}
          readOnly
          autoComplete="off"
          spellCheck={false}
        />
        {copyStatus && (
          <p role="status" className="text-muted-foreground text-sm">
            {copyStatus}
          </p>
        )}
        <DialogFooter>
          <DialogClose render={<Button type="button" variant="outline" />}>Done</DialogClose>
          <Button type="button" onClick={() => void copy()}>
            Copy token
          </Button>
        </DialogFooter>
      </div>
    );
  }

  return (
    <form noValidate onSubmit={submit}>
      <FieldGroup className="gap-4">
        <SiteField
          sites={sites}
          initial={sites.length === 1 ? sites[0].id : undefined}
          error={errors.siteId}
        />
        <RequestError error={mutation.error} />
        <DialogFooter>
          <DialogClose render={<Button type="button" variant="outline" />}>Cancel</DialogClose>
          <Button type="submit" disabled={mutation.isPending}>
            {mutation.isPending ? "Generating…" : "Generate token"}
          </Button>
        </DialogFooter>
      </FieldGroup>
    </form>
  );
}
