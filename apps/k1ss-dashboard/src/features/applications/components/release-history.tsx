import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@k1ss/components/alert-dialog";
import { Button } from "@k1ss/components/button";
import { useMutation, useQuery } from "@tanstack/react-query";
import { useState } from "react";

import { RequestError } from "../../auth/components/forms";
import { applicationsApi, releasesQuery } from "../api";
import type { Environment, EnvironmentState, ReleaseSummary } from "../schemas";

type Props = {
  sessionId: string;
  applicationId: string;
  environments: Environment[];
  states: EnvironmentState[];
  canManage: boolean;
  onRestore: () => Promise<void>;
};

type Selection = {
  release: ReleaseSummary;
  operationId: string;
};

export function ReleaseHistory({
  sessionId,
  applicationId,
  environments,
  states,
  canManage,
  onRestore,
}: Props) {
  const releases = useQuery(releasesQuery(sessionId, applicationId));
  const [selection, setSelection] = useState<Selection | null>(null);
  const restore = useMutation({
    mutationFn: ({ release, operationId }: Selection) =>
      applicationsApi.restoreRelease(applicationId, release.environmentId, release.id, operationId),
    onSuccess: async () => {
      setSelection(null);
      await onRestore();
    },
  });
  const selectedEnvironment = environments.find(
    ({ id }) => id === selection?.release.environmentId,
  );

  return (
    <section className="space-y-2">
      <h2 className="font-medium">Releases</h2>
      <RequestError error={releases.error} />
      {releases.data?.length === 0 && (
        <p className="text-muted-foreground">No verified releases yet.</p>
      )}
      <ul className="space-y-2">
        {releases.data?.map((release) => {
          const environment = environments.find(({ id }) => id === release.environmentId);
          const state = states.find(({ environmentId }) => environmentId === release.environmentId);
          const applied = state?.phase === "succeeded" && state.releaseId === release.id;
          const operationId = state?.operationId;
          const restorable =
            operationId &&
            !state.suspended &&
            !applied &&
            (state.phase === "succeeded" || state.phase === "failed");
          return (
            <li key={release.id} className="space-y-1">
              <div className="flex flex-wrap items-center gap-2">
                <span>
                  {environment?.name ?? release.environmentId} · {release.id.slice(0, 8)} · Revision{" "}
                  {release.revision} · {new Date(release.createdAt).toLocaleString()}
                  {applied && " · Applied"}
                </span>
                {canManage && restorable && (
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => {
                      restore.reset();
                      setSelection({ release, operationId });
                    }}
                  >
                    Restore release
                  </Button>
                )}
              </div>
              <details className="text-muted-foreground">
                <summary>Image digests</summary>
                {release.images.map((image, index) => (
                  <p key={index} className="break-all">
                    {image}
                  </p>
                ))}
              </details>
            </li>
          );
        })}
      </ul>
      <AlertDialog
        open={selection !== null}
        onOpenChange={(open) => {
          if (!open && !restore.isPending) setSelection(null);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Restore release to {selectedEnvironment?.name}?</AlertDialogTitle>
            <AlertDialogDescription>
              Apply revision {selection?.release.revision} with its original image digests, the
              current secret values, and the existing volumes.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <RequestError error={restore.error} />
          <AlertDialogFooter>
            <AlertDialogCancel disabled={restore.isPending}>Cancel</AlertDialogCancel>
            <Button
              disabled={!selection || restore.isPending}
              onClick={() => selection && restore.mutate(selection)}
            >
              Restore release
            </Button>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </section>
  );
}
