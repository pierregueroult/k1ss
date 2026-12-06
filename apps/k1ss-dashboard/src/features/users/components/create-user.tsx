import { Alert, AlertDescription } from "@k1ss/components/alert";
import { Button } from "@k1ss/components/button";
import { Card, CardContent, CardDescription, CardHeader } from "@k1ss/components/card";
import { Field, FieldError, FieldGroup, FieldLabel } from "@k1ss/components/field";
import { NativeSelect, NativeSelectOption } from "@k1ss/components/native-select";
import { useMutation } from "@tanstack/react-query";
import type { FormEvent } from "react";

import { RequestError, TextField } from "../../auth/components/forms";
import { useCheckSession } from "../../auth/hooks/identity";
import { formText, useValidation } from "../../auth/hooks/validation";
import { createUserSchema } from "../../auth/schemas";
import { usersApi } from "../api";
import { useRefreshUsers } from "../hooks/queries";

export function CreateUser() {
  const { errors, validate } = useValidation();
  const checkSession = useCheckSession();
  const refreshUsers = useRefreshUsers();
  const mutation = useMutation({
    mutationFn: usersApi.create,
    onError: checkSession,
    onSuccess: refreshUsers,
    gcTime: 0,
  });

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (mutation.isPending) return;
    mutation.reset();
    const formElement = event.currentTarget;
    const form = new FormData(formElement);
    const input = validate(createUserSchema, {
      name: formText(form, "name"),
      email: formText(form, "email"),
      password: formText(form, "password"),
      role: formText(form, "role"),
    });
    if (input) mutation.mutate(input, { onSuccess: () => formElement.reset() });
  }

  return (
    <Card>
      <CardHeader>
        <h2 className="text-base font-semibold">Create a user</h2>
        <CardDescription>Add a member or an administrator to this instance.</CardDescription>
      </CardHeader>
      <CardContent>
        <form noValidate onSubmit={submit}>
          <FieldGroup className="gap-4">
            <TextField name="name" label="Name" autoComplete="off" error={errors.name} required />
            <TextField
              name="email"
              label="Email"
              type="email"
              autoComplete="off"
              error={errors.email}
              required
            />
            <TextField
              name="password"
              label="Initial password"
              type="password"
              autoComplete="new-password"
              error={errors.password}
              required
            />
            <Field data-invalid={Boolean(errors.role)}>
              <FieldLabel htmlFor="create-user-role">Role</FieldLabel>
              <NativeSelect
                id="create-user-role"
                name="role"
                defaultValue="member"
                aria-invalid={Boolean(errors.role)}
                aria-describedby={errors.role ? "create-user-role-error" : undefined}
              >
                <NativeSelectOption value="member">Member</NativeSelectOption>
                <NativeSelectOption value="admin">Admin</NativeSelectOption>
              </NativeSelect>
              {errors.role && <FieldError id="create-user-role-error">{errors.role}</FieldError>}
            </Field>
            <RequestError error={mutation.error} />
            {mutation.data && (
              <Alert role="status">
                <AlertDescription>Account created for {mutation.data.email}.</AlertDescription>
              </Alert>
            )}
            <Button type="submit" className="self-start" disabled={mutation.isPending}>
              {mutation.isPending ? "Creating…" : "Create user"}
            </Button>
          </FieldGroup>
        </form>
      </CardContent>
    </Card>
  );
}
