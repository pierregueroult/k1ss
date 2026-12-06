import { Alert, AlertDescription } from "@k1ss/components/alert";
import { Button } from "@k1ss/components/button";
import { Card, CardContent, CardDescription, CardHeader } from "@k1ss/components/card";
import { Checkbox } from "@k1ss/components/checkbox";
import { Field, FieldGroup, FieldLabel } from "@k1ss/components/field";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import type { FormEvent } from "react";

import { authApi, identityQuery, sessionsKey } from "../api";
import { useCheckSession, useIdentity } from "../hooks/identity";
import { formText, useValidation } from "../hooks/validation";
import { changePasswordSchema, updateUserSchema } from "../schemas";
import { RequestError, TextField } from "./forms";

export function ProfileSettings() {
  const { user, session } = useIdentity();
  const client = useQueryClient();
  const checkSession = useCheckSession();
  const { errors, validate } = useValidation();
  const mutation = useMutation({
    mutationFn: authApi.updateUser,
    onError: checkSession,
    onSuccess: async (updatedUser) => {
      await client.cancelQueries({ queryKey: identityQuery.queryKey });
      client.setQueryData(identityQuery.queryKey, (identity) =>
        identity?.session.id === session.id ? { ...identity, user: updatedUser } : identity,
      );
    },
  });

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (mutation.isPending) return;
    mutation.reset();
    const input = validate(updateUserSchema, {
      name: formText(new FormData(event.currentTarget), "name"),
    });
    if (input) mutation.mutate(input);
  }

  return (
    <Card>
      <CardHeader>
        <h2 className="text-base font-semibold">Profile</h2>
        <CardDescription>Change your display name.</CardDescription>
      </CardHeader>
      <CardContent>
        <form noValidate onSubmit={submit}>
          <FieldGroup className="gap-4">
            <TextField
              key={user.name}
              name="name"
              label="Display name"
              defaultValue={user.name}
              autoComplete="name"
              error={errors.name}
              required
            />
            <RequestError error={mutation.error} />
            {mutation.isSuccess && (
              <Alert role="status">
                <AlertDescription>Name updated.</AlertDescription>
              </Alert>
            )}
            <Button type="submit" className="self-start" disabled={mutation.isPending}>
              {mutation.isPending ? "Saving…" : "Save name"}
            </Button>
          </FieldGroup>
        </form>
      </CardContent>
    </Card>
  );
}

export function PasswordSettings() {
  const client = useQueryClient();
  const checkSession = useCheckSession();
  const { errors, validate } = useValidation();
  const mutation = useMutation({
    mutationFn: authApi.changePassword,
    onError: checkSession,
    onSuccess: () => client.invalidateQueries({ queryKey: sessionsKey }),
    gcTime: 0,
  });

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (mutation.isPending) return;
    mutation.reset();
    const formElement = event.currentTarget;
    const form = new FormData(formElement);
    const input = validate(changePasswordSchema, {
      currentPassword: formText(form, "currentPassword"),
      newPassword: formText(form, "newPassword"),
      revokeOtherSessions: form.has("revokeOtherSessions"),
    });
    if (input) mutation.mutate(input, { onSuccess: () => formElement.reset() });
  }

  return (
    <Card>
      <CardHeader>
        <h2 className="text-base font-semibold">Change password</h2>
        <CardDescription>Use at least 12 characters for your new password.</CardDescription>
      </CardHeader>
      <CardContent>
        <form noValidate onSubmit={submit}>
          <FieldGroup className="gap-4">
            <TextField
              name="currentPassword"
              label="Current password"
              type="password"
              autoComplete="current-password"
              error={errors.currentPassword}
              required
            />
            <TextField
              name="newPassword"
              label="New password"
              type="password"
              autoComplete="new-password"
              error={errors.newPassword}
              required
            />
            <Field orientation="horizontal" className="items-center gap-2">
              <Checkbox name="revokeOtherSessions" id="revoke-on-password-change" defaultChecked />
              <FieldLabel htmlFor="revoke-on-password-change">Sign out other sessions</FieldLabel>
            </Field>
            <RequestError error={mutation.error} />
            {mutation.isSuccess && (
              <Alert role="status">
                <AlertDescription>Password changed.</AlertDescription>
              </Alert>
            )}
            <Button type="submit" className="self-start" disabled={mutation.isPending}>
              {mutation.isPending ? "Changing…" : "Change password"}
            </Button>
          </FieldGroup>
        </form>
      </CardContent>
    </Card>
  );
}
