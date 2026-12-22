import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@k1ss/components/alert-dialog";
import { Button } from "@k1ss/components/button";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import type { FormEvent } from "react";

import { RequestError, TextField } from "../../auth/components/forms";
import { useCheckSession, useIdentity } from "../../auth/hooks/identity";
import { formText, useValidation } from "../../auth/hooks/validation";
import { clustersApi, clustersQuery } from "../api";
import { namespaceSchema } from "../schemas";
import type { Summary } from "../schemas";

export function Namespaces({ cluster, canManage }: { cluster: Summary; canManage: boolean }) {
  const { session } = useIdentity();
  const checkSession = useCheckSession();
  const { errors, validate } = useValidation();
  const client = useQueryClient();
  const mutation = useMutation({
    mutationFn: (body: { name: string; uid?: string }) => clustersApi.namespace(cluster.id, body),
    onError: checkSession,
    onSuccess: () =>
      void client.invalidateQueries({ queryKey: clustersQuery(session.id).queryKey }),
  });

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = event.currentTarget;
    const input = validate(namespaceSchema, { name: formText(new FormData(form), "name").trim() });
    if (input) mutation.mutate(input, { onSuccess: () => form.reset() });
  }

  return (
    <section aria-label="Namespaces" className="grid min-w-0 gap-2">
      <h3 className="text-sm font-semibold">Namespaces</h3>
      {canManage && (
        <form className="flex items-end gap-2" onSubmit={submit}>
          <div className="min-w-0 flex-1">
            <TextField label="Namespace name" name="name" error={errors.name} required />
          </div>
          <Button type="submit" disabled={mutation.isPending}>
            Create namespace
          </Button>
        </form>
      )}
      <RequestError error={mutation.error} />
      {cluster.inventory?.namespaces ? (
        <ul className="grid divide-y">
          {cluster.inventory.namespaces.map(({ name, uid, phase }) => (
            <li
              key={uid}
              className="flex min-h-8 flex-wrap items-center justify-between gap-2 text-sm"
            >
              <span>
                {name} <span className="text-muted-foreground text-xs">· {phase}</span>
              </span>
              {canManage &&
                name !== "default" &&
                !name.startsWith("kube-") &&
                !name.startsWith("k1ss-") &&
                phase === "Active" && (
                  <AlertDialog>
                    <AlertDialogTrigger
                      render={
                        <Button
                          type="button"
                          variant="ghost"
                          size="sm"
                          aria-label={`Delete namespace ${name}`}
                        />
                      }
                    >
                      Delete
                    </AlertDialogTrigger>
                    <AlertDialogContent>
                      <AlertDialogHeader>
                        <AlertDialogTitle>Delete namespace {name}?</AlertDialogTitle>
                        <AlertDialogDescription>
                          Kubernetes will delete the resources in this namespace.
                        </AlertDialogDescription>
                      </AlertDialogHeader>
                      <AlertDialogFooter>
                        <AlertDialogCancel>Cancel</AlertDialogCancel>
                        <AlertDialogAction
                          variant="destructive"
                          disabled={mutation.isPending}
                          onClick={() => mutation.mutate({ name, uid })}
                        >
                          Delete namespace
                        </AlertDialogAction>
                      </AlertDialogFooter>
                    </AlertDialogContent>
                  </AlertDialog>
                )}
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-muted-foreground text-xs">Namespace inventory unavailable.</p>
      )}
      {cluster.namespaceOperations.length > 0 && (
        <ul
          aria-label="Recent namespace operations"
          className="text-muted-foreground grid gap-1 text-xs"
        >
          {cluster.namespaceOperations.map(({ id, name, action, phase }) => (
            <li key={id}>
              {action === "create" ? "Create" : "Delete"} {name} · {phase}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
