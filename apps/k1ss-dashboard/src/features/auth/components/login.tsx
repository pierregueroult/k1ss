import { Button } from "@k1ss/components/button";
import { Card, CardContent, CardHeader } from "@k1ss/components/card";
import { Checkbox } from "@k1ss/components/checkbox";
import { Field, FieldGroup, FieldLabel } from "@k1ss/components/field";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import type { FormEvent } from "react";

import { authApi, identityQuery, sessionsKey } from "../api";
import { formText, useValidation } from "../hooks/validation";
import { signInSchema } from "../schemas";
import { RequestError, TextField } from "./forms";

export function Login() {
  const queryClient = useQueryClient();
  const { errors, validate } = useValidation();
  const mutation = useMutation({
    mutationFn: authApi.signIn,
    gcTime: 0,
    onSuccess: async (identity) => {
      await queryClient.cancelQueries({ queryKey: identityQuery.queryKey });
      queryClient.removeQueries({ queryKey: sessionsKey });
      queryClient.setQueryData(identityQuery.queryKey, identity);
    },
  });

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (mutation.isPending) return;
    mutation.reset();
    const form = new FormData(event.currentTarget);
    const input = validate(signInSchema, {
      email: formText(form, "email"),
      password: formText(form, "password"),
      rememberMe: form.has("rememberMe"),
    });
    if (input) mutation.mutate(input);
  }

  return (
    <main className="bg-muted/40 grid min-h-svh place-items-center px-5 py-10">
      <Card className="w-full max-w-[25rem] gap-6 py-7 shadow-sm">
        <CardHeader>
          <h1 className="text-2xl font-semibold tracking-tight">Sign in</h1>
        </CardHeader>
        <CardContent>
          <form noValidate onSubmit={submit}>
            <FieldGroup className="gap-4">
              <TextField
                name="email"
                label="Email"
                type="email"
                autoComplete="username"
                error={errors.email}
                required
              />
              <TextField
                name="password"
                label="Password"
                type="password"
                autoComplete="current-password"
                error={errors.password}
                required
              />
              <Field orientation="horizontal" className="items-center gap-2">
                <Checkbox name="rememberMe" id="remember-me" defaultChecked />
                <FieldLabel htmlFor="remember-me">Keep me signed in</FieldLabel>
              </Field>
              <RequestError error={mutation.error} />
              <Button type="submit" className="h-10 w-full" disabled={mutation.isPending}>
                {mutation.isPending ? "Signing in…" : "Sign in"}
              </Button>
            </FieldGroup>
          </form>
        </CardContent>
      </Card>
    </main>
  );
}
