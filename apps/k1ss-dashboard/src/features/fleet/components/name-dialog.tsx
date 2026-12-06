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
import { useFleetMutation } from "../hooks/mutation";
import { nameInputSchema } from "../schemas";

type NameDialogProps = {
  label: string;
  title: string;
  description: string;
  initial?: string;
  action: (input: { name: string }) => Promise<unknown>;
};

export function NameDialog(props: NameDialogProps) {
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger render={<Button type="button" variant="outline" size="sm" />}>
        {props.label}
      </DialogTrigger>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{props.title}</DialogTitle>
          <DialogDescription>{props.description}</DialogDescription>
        </DialogHeader>
        {open && <NameForm {...props} onSaved={() => setOpen(false)} />}
      </DialogContent>
    </Dialog>
  );
}

function NameForm({ initial, action, onSaved }: NameDialogProps & { onSaved: () => void }) {
  const { errors, validate } = useValidation();
  const mutation = useFleetMutation(action, onSaved);

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (mutation.isPending) return;
    mutation.reset();
    const input = validate(nameInputSchema, {
      name: formText(new FormData(event.currentTarget), "name"),
    });
    if (input) mutation.mutate(input);
  }

  return (
    <form noValidate onSubmit={submit}>
      <FieldGroup className="gap-4">
        <TextField name="name" label="Name" defaultValue={initial} error={errors.name} required />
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
