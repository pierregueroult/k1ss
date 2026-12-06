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

const operationLabels = {
  remove: "Remove worker",
  cordon: "Cordon",
  uncordon: "Uncordon",
  drain: "Drain",
};

const descriptions = {
  remove:
    "Kubernetes will drain the worker. k1ss will preserve its local data and keep the machine in Fleet.",
  cordon: "Kubernetes will stop scheduling new workloads on this node.",
  uncordon: "Kubernetes will allow new workloads to run on this node again.",
  drain:
    "Kubernetes will cordon the node and evict eligible workloads. The node stays in the cluster.",
};

export function NodeOperation({
  clusterId,
  nodeId,
  name,
  retry,
  action,
}: {
  clusterId: string;
  nodeId: string;
  name: string;
  retry: boolean;
  action: keyof typeof operationLabels;
}) {
  const { session } = useIdentity();
  const checkSession = useCheckSession();
  const client = useQueryClient();
  const id = useId();
  const [allowEmptyDir, setAllowEmptyDir] = useState(false);
  const [open, setOpen] = useState(false);
  const label = operationLabels[action];
  const mutation = useMutation({
    mutationFn: () =>
      action === "remove"
        ? clustersApi.removeWorker(clusterId, nodeId, allowEmptyDir)
        : clustersApi.maintainNode(clusterId, nodeId, action, allowEmptyDir),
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
            aria-label={`${retry ? "Retry " : ""}${label} ${name}`}
          />
        }
      >
        {retry ? `Retry ${label.toLowerCase()}` : label}
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>
            {retry ? "Retry " : ""}
            {label} {name}?
          </AlertDialogTitle>
          <AlertDialogDescription>{descriptions[action]}</AlertDialogDescription>
        </AlertDialogHeader>
        {(action === "remove" || action === "drain") && (
          <Field orientation="horizontal" className="items-center gap-2">
            <Checkbox
              id={id}
              checked={allowEmptyDir}
              onCheckedChange={(checked) => setAllowEmptyDir(checked === true)}
            />
            <FieldLabel htmlFor={id}>
              Allow eviction of pods with temporary emptyDir data
            </FieldLabel>
          </Field>
        )}
        <RequestError error={mutation.error} />
        <AlertDialogFooter>
          <AlertDialogCancel disabled={mutation.isPending}>Cancel</AlertDialogCancel>
          <AlertDialogAction
            variant={action === "remove" ? "destructive" : "default"}
            disabled={mutation.isPending}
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
