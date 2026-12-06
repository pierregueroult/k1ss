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

import { identityQuery } from "../../auth/api";
import { RequestError, TextField } from "../../auth/components/forms";
import { useCheckSession, useIdentity } from "../../auth/hooks/identity";
import { formText, useValidation } from "../../auth/hooks/validation";
import { managedUserSchema } from "../../auth/schemas";
import type { User } from "../../auth/schemas";
import { usersApi } from "../api";
import { useRefreshUsers } from "../hooks/queries";

export function EditUser({ user, lockRole }: { user: User; lockRole: boolean }) {
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger
        render={<Button type="button" variant="ghost" size="sm" aria-label={`Edit ${user.name}`} />}
      >
        Edit
      </DialogTrigger>
      <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>Edit {user.name}</DialogTitle>
          <DialogDescription>
            Changing the email, role or password signs this user out.
          </DialogDescription>
        </DialogHeader>
        {open && <EditForm user={user} lockRole={lockRole} onSaved={() => setOpen(false)} />}
      </DialogContent>
    </Dialog>
  );
}

function EditForm({
  user,
  lockRole,
  onSaved,
}: {
  user: User;
  lockRole: boolean;
  onSaved: () => void;
}) {
  const { errors, validate } = useValidation();
  const id = useId();
  const { user: actor } = useIdentity();
  const client = useQueryClient();
  const refreshUsers = useRefreshUsers();
  const checkSession = useCheckSession();
  const mutation = useMutation({
    mutationFn: (body: Parameters<typeof usersApi.update>[1]) => usersApi.update(user.id, body),
    onError: checkSession,
    gcTime: 0,
    onSuccess: () => {
      onSaved();
      void refreshUsers();
      if (actor.id === user.id) void client.invalidateQueries({ queryKey: identityQuery.queryKey });
    },
  });

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (mutation.isPending) return;
    mutation.reset();
    const form = new FormData(event.currentTarget);
    const input = validate(managedUserSchema, {
      name: formText(form, "name"),
      email: formText(form, "email"),
      role: lockRole ? user.role : formText(form, "role"),
      password: formText(form, "password") || undefined,
      revokeSessions: form.has("revokeSessions"),
    });
    if (input) mutation.mutate(input);
  }

  return (
    <form noValidate onSubmit={submit}>
      <FieldGroup className="gap-4">
        <TextField name="name" label="Name" defaultValue={user.name} error={errors.name} required />
        <TextField
          name="email"
          label="Email"
          type="email"
          defaultValue={user.email}
          error={errors.email}
          required
        />
        {!lockRole && (
          <Field data-invalid={Boolean(errors.role)}>
            <FieldLabel htmlFor={`${id}-role`}>Role</FieldLabel>
            <NativeSelect
              id={`${id}-role`}
              name="role"
              defaultValue={user.role}
              aria-invalid={Boolean(errors.role)}
              aria-describedby={errors.role ? `${id}-role-error` : undefined}
            >
              <NativeSelectOption value="member">Member</NativeSelectOption>
              <NativeSelectOption value="admin">Admin</NativeSelectOption>
            </NativeSelect>
            {errors.role && <FieldError id={`${id}-role-error`}>{errors.role}</FieldError>}
          </Field>
        )}
        <TextField
          name="password"
          label="New password (optional)"
          type="password"
          autoComplete="new-password"
          error={errors.password}
        />
        <Field orientation="horizontal" className="items-center gap-2">
          <Checkbox id={`${id}-sessions`} name="revokeSessions" />
          <FieldLabel htmlFor={`${id}-sessions`}>Revoke all sessions</FieldLabel>
        </Field>
        <RequestError error={mutation.error} />
        <DialogFooter>
          <DialogClose render={<Button type="button" variant="outline" />}>Cancel</DialogClose>
          <Button type="submit" disabled={mutation.isPending}>
            {mutation.isPending ? "Saving…" : "Save changes"}
          </Button>
        </DialogFooter>
      </FieldGroup>
    </form>
  );
}
