import { Badge } from "@k1ss/components/badge";
import { Button } from "@k1ss/components/button";
import { Input } from "@k1ss/components/input";
import { useState, type FormEvent } from "react";

import { RequestError } from "../../auth/components/forms";
import { secretsApi } from "../api";
import type { Environment, Secret } from "../schemas";

type Props = {
  applicationId: string;
  environments: Environment[];
  /**
   * The password secrets of the PostgreSQL databases, generated or provided:
   * they cannot be rotated.
   */
  databasePasswords: ReadonlySet<string>;
  secrets: Secret[];
  onChange: () => Promise<void>;
};

export function ApplicationSecrets({
  applicationId,
  environments,
  databasePasswords,
  secrets,
  onChange,
}: Props) {
  const [rotation, setRotation] = useState<Secret | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error | null>(null);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = event.currentTarget;
    const data = new FormData(form);
    const value = String(data.get("value") ?? "");
    form.reset();
    setBusy(true);
    setError(null);
    try {
      if (rotation) {
        await secretsApi.rotate(applicationId, rotation.id, rotation.version, value);
      } else {
        const scope = String(data.get("environment") ?? "");
        await secretsApi.create(
          applicationId,
          String(data.get("name") ?? ""),
          scope || null,
          value,
        );
      }
      setRotation(null);
      await onChange();
    } catch (failure) {
      setError(failure instanceof Error ? failure : new Error("Could not save the secret."));
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="space-y-3">
      <h2 className="font-medium">Secrets</h2>
      <RequestError error={error} />
      {secrets.length > 0 && (
        <ul className="space-y-1">
          {secrets.map((secret) => (
            <li className="flex flex-wrap items-center justify-between gap-2" key={secret.id}>
              <span className="flex min-w-0 flex-wrap items-center gap-2">
                <span className="break-all">
                  {secret.name} ·{" "}
                  {environments.find(({ id }) => id === secret.environmentId)?.name ??
                    "Application"}{" "}
                  · v{secret.version}
                </span>
                {databasePasswords.has(secret.id) && (
                  <Badge variant="secondary">Database password</Badge>
                )}
              </span>
              {databasePasswords.has(secret.id) ? (
                <span className="text-muted-foreground text-xs">Not rotatable</span>
              ) : (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  disabled={busy}
                  onClick={() => {
                    setRotation(secret);
                    setError(null);
                  }}
                >
                  Rotate {secret.name}
                </Button>
              )}
            </li>
          ))}
        </ul>
      )}
      <form key={rotation?.id ?? "new-secret"} onSubmit={submit}>
        <fieldset disabled={busy} className="grid items-end gap-2 md:grid-cols-4">
          {rotation ? (
            <p className="md:col-span-2">Rotate {rotation.name}</p>
          ) : (
            <>
              <label className="space-y-1 text-sm">
                Secret name
                <Input name="name" required maxLength={128} />
              </label>
              <label className="space-y-1 text-sm">
                Scope
                <select
                  name="environment"
                  className="bg-background block h-9 w-full rounded-md border px-2"
                >
                  <option value="">Application</option>
                  {environments.map(({ id, name }) => (
                    <option key={id} value={id}>
                      {name}
                    </option>
                  ))}
                </select>
              </label>
            </>
          )}
          <label className="space-y-1 text-sm">
            Secret value
            <Input required name="value" type="password" autoComplete="new-password" />
          </label>
          <div className="flex gap-2">
            <Button type="submit">{rotation ? "Save rotation" : "Add secret"}</Button>
            {rotation && (
              <Button type="button" variant="ghost" onClick={() => setRotation(null)}>
                Cancel
              </Button>
            )}
          </div>
        </fieldset>
      </form>
    </section>
  );
}
