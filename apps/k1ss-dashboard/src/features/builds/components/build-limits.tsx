import { Button } from "@k1ss/components/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@k1ss/components/card";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { FormEvent } from "react";

import { RequestError, TextField } from "../../auth/components/forms";
import { useCheckSession, useIdentity } from "../../auth/hooks/identity";
import { formText, useValidation } from "../../auth/hooks/validation";
import { buildSettingsApi, buildSettingsQuery } from "../api";
import { buildSettingsSchema, type BuildSettings } from "../schemas";

export function BuildLimits() {
  const { session, user } = useIdentity();
  const canManage = user.role === "owner" || user.role === "admin";
  const settings = useQuery(buildSettingsQuery(session.id));

  return (
    <Card className="min-w-0">
      <CardHeader>
        <CardTitle>Build limits</CardTitle>
        <CardDescription>
          {canManage
            ? "Every build in the fleet runs under these limits."
            : "Every build in the fleet runs under these limits. Only an owner or an admin can change them."}
        </CardDescription>
      </CardHeader>
      <CardContent className="grid gap-4">
        {settings.isPending && (
          <p role="status" className="text-muted-foreground text-sm">
            Loading build limits…
          </p>
        )}
        <RequestError error={settings.error} />
        {settings.data && <LimitsForm settings={settings.data} canManage={canManage} />}
      </CardContent>
    </Card>
  );
}

function LimitsForm({ settings, canManage }: { settings: BuildSettings; canManage: boolean }) {
  const { session } = useIdentity();
  const client = useQueryClient();
  const checkSession = useCheckSession();
  const { errors, validate } = useValidation();
  const mutation = useMutation({
    mutationFn: buildSettingsApi.update,
    onError: checkSession,
    onSuccess: (saved) => client.setQueryData(buildSettingsQuery(session.id).queryKey, saved),
  });

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (mutation.isPending) return;
    const form = new FormData(event.currentTarget);
    const number = (name: string) => {
      const text = formText(form, name).trim();
      return text === "" ? Number.NaN : Number(text);
    };
    const input = validate(buildSettingsSchema, {
      maxSourceMib: number("maxSourceMib"),
      timeoutMinutes: number("timeoutMinutes"),
      concurrency: number("concurrency"),
    });
    if (input) mutation.mutate(input);
  }

  return (
    <form className="grid gap-4" onSubmit={submit} noValidate>
      <fieldset disabled={!canManage || mutation.isPending} className="grid gap-4 sm:grid-cols-3">
        <TextField
          label="Source archive (MiB)"
          name="maxSourceMib"
          type="number"
          min={16}
          max={8192}
          defaultValue={String(settings.maxSourceMib)}
          error={errors.maxSourceMib}
        />
        <TextField
          label="Build timeout (minutes)"
          name="timeoutMinutes"
          type="number"
          min={1}
          max={240}
          defaultValue={String(settings.timeoutMinutes)}
          error={errors.timeoutMinutes}
        />
        <TextField
          label="Concurrent builds"
          name="concurrency"
          type="number"
          min={1}
          max={8}
          defaultValue={String(settings.concurrency)}
          error={errors.concurrency}
        />
      </fieldset>
      <RequestError error={mutation.error} />
      {mutation.isSuccess && (
        <p role="status" className="text-muted-foreground text-sm">
          Build limits saved.
        </p>
      )}
      {canManage && (
        <Button type="submit" className="justify-self-start" disabled={mutation.isPending}>
          {mutation.isPending ? "Saving…" : "Save build limits"}
        </Button>
      )}
    </form>
  );
}
