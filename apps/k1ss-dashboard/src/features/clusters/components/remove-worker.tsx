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
import { Checkbox } from "@k1ss/components/checkbox";
import { Field, FieldLabel } from "@k1ss/components/field";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useId, useState } from "react";

import { RequestError } from "../../auth/components/forms";
import { useCheckSession, useIdentity } from "../../auth/hooks/identity";
import { clustersApi, clustersQuery } from "../api";

export function RemoveWorker({
  clusterId,
  nodeId,
  name,
  retry,
}: {
  clusterId: string;
  nodeId: string;
  name: string;
  retry: boolean;
}) {
  const { session } = useIdentity();
  const checkSession = useCheckSession();
  const client = useQueryClient();
  const id = useId();
  const [allowEmptyDir, setAllowEmptyDir] = useState(false);
  const [open, setOpen] = useState(false);
  const mutation = useMutation({
    mutationFn: () => clustersApi.removeWorker(clusterId, nodeId, allowEmptyDir),
    onError: checkSession,
    onSuccess: async () => {
      await client.invalidateQueries({ queryKey: clustersQuery(session.id).queryKey });
      setOpen(false);
    },
  });

  return (
    <AlertDialog
      open={open}
      onOpenChange={(next) => {
        if (mutation.isPending) return;
        if (next) setAllowEmptyDir(false);
        setOpen(next);
      }}
    >
      <AlertDialogTrigger
        render={
          <Button
            type="button"
            size="sm"
            variant="ghost"
            aria-label={`${retry ? "Retry removal of" : "Remove worker"} ${name}`}
          />
        }
      >
        {retry ? "Retry removal" : "Remove"}
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>
            {retry ? "Retry removing" : "Remove worker"} {name}?
          </AlertDialogTitle>
          <AlertDialogDescription>
            Kubernetes will drain the worker. k1ss will preserve its local data and keep the machine
            in Fleet.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <Field orientation="horizontal" className="items-center gap-2">
          <Checkbox
            id={id}
            checked={allowEmptyDir}
            onCheckedChange={(checked) => setAllowEmptyDir(checked === true)}
          />
          <FieldLabel htmlFor={id}>Allow eviction of pods with temporary emptyDir data</FieldLabel>
        </Field>
        <RequestError error={mutation.error} />
        <AlertDialogFooter>
          <AlertDialogCancel disabled={mutation.isPending}>Cancel</AlertDialogCancel>
          <AlertDialogAction
            variant="destructive"
            disabled={mutation.isPending}
            onClick={(event) => {
              event.preventDefault();
              mutation.mutate();
            }}
          >
            {mutation.isPending ? "Queuing…" : "Remove worker"}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
