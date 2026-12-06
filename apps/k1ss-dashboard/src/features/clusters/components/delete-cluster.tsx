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
import { Field, FieldLabel } from "@k1ss/components/field";
import { Input } from "@k1ss/components/input";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useId, useState } from "react";

import { RequestError } from "../../auth/components/forms";
import { useCheckSession, useIdentity } from "../../auth/hooks/identity";
import { clustersApi, clustersQuery } from "../api";
import type { Summary } from "../schemas";

export function DeleteCluster({ cluster }: { cluster: Summary }) {
  const { session } = useIdentity();
  const client = useQueryClient();
  const checkSession = useCheckSession();
  const id = useId();
  const [open, setOpen] = useState(false);
  const [name, setName] = useState("");
  const [choice, setChoice] = useState<"preserve" | "destroy">("preserve");
  const mode = cluster.deletionMode ?? choice;
  const mutation = useMutation({
    mutationFn: () => clustersApi.deleteCluster(cluster.id, { name, mode }),
    onError: checkSession,
    onSuccess: async () => {
      await client.invalidateQueries({ queryKey: clustersQuery(session.id).queryKey });
      setOpen(false);
    },
  });
  const label = cluster.deletionMode ? "Retry deletion" : "Delete cluster";

  return (
    <AlertDialog
      open={open}
      onOpenChange={(next) => {
        if (mutation.isPending) return;
        if (next) {
          setName("");
          setChoice("preserve");
          mutation.reset();
        }
        setOpen(next);
      }}
    >
      <AlertDialogTrigger render={<Button type="button" size="sm" variant="outline" />}>
        {label}
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{label}</AlertDialogTitle>
          <AlertDialogDescription>
            k1ss stops Kubernetes workloads on every cluster node. All machines stay in Fleet.
          </AlertDialogDescription>
        </AlertDialogHeader>
        {cluster.deletionMode ? (
          <p className="text-sm">{mode === "destroy" ? "Destroy K3s data" : "Archive K3s data"}</p>
        ) : (
          <fieldset className="grid gap-2 text-sm">
            <legend className="mb-1 font-medium">K3s data on each machine</legend>
            <label className="flex items-center gap-2">
              <input
                type="radio"
                name={id}
                checked={mode === "preserve"}
                onChange={() => setChoice("preserve")}
              />
              Archive configuration, datastore and managed local data
            </label>
            <label className="flex items-center gap-2">
              <input
                type="radio"
                name={id}
                checked={mode === "destroy"}
                onChange={() => setChoice("destroy")}
              />
              Permanently delete configuration, datastore and managed local data
            </label>
          </fieldset>
        )}
        <Field>
          <FieldLabel htmlFor={id}>Type {cluster.name} to confirm</FieldLabel>
          <Input id={id} value={name} onChange={(event) => setName(event.target.value)} />
        </Field>
        <RequestError error={mutation.error} />
        <AlertDialogFooter>
          <AlertDialogCancel disabled={mutation.isPending}>Cancel</AlertDialogCancel>
          <AlertDialogAction
            variant="destructive"
            disabled={name !== cluster.name || mutation.isPending}
            onClick={(event) => {
              event.preventDefault();
              mutation.mutate();
            }}
          >
            {mutation.isPending ? "Queuing…" : label}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
