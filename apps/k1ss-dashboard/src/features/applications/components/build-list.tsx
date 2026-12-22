import { Badge } from "@k1ss/components/badge";
import { Button } from "@k1ss/components/button";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@k1ss/components/table";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useEffect, useState } from "react";

import { RequestError } from "../../auth/components/forms";
import { useCheckSession, useIdentity } from "../../auth/hooks/identity";
import { buildsApi, buildsQuery } from "../api";
import type { Build, Component } from "../schemas";
import { BuildLog } from "./build-log";

const phaseLabels = {
  queued: "Queued",
  building: "Building",
  ready: "Ready",
  failed: "Failed",
} satisfies Record<Build["phase"], string>;

const phaseVariants = {
  queued: "outline",
  building: "secondary",
  ready: "default",
  failed: "destructive",
} as const satisfies Record<Build["phase"], string>;

type Props = {
  applicationId: string;
  components: Component[];
  builds: Build[];
  canManage: boolean;
};

export function BuildList({ applicationId, components, builds, canManage }: Props) {
  const { session } = useIdentity();
  const client = useQueryClient();
  const checkSession = useCheckSession();
  const [openId, setOpenId] = useState<string | null>(null);
  // Build errors and logs can quote the Dockerfile: the controller shows them
  // to owners and admins only.
  const opened = canManage ? builds.find(({ id }) => id === openId) : undefined;
  const now = useNow(builds.some(({ phase }) => phase === "building"));
  const retry = useMutation({
    mutationFn: (buildId: string) => buildsApi.retry(applicationId, buildId),
    onError: checkSession,
    onSuccess: () =>
      client.invalidateQueries({ queryKey: buildsQuery(session.id, applicationId).queryKey }),
  });

  if (builds.length === 0) return <p className="text-muted-foreground">No builds recorded.</p>;

  return (
    <div className="grid min-w-0 gap-2">
      <RequestError error={retry.error} />
      <Table aria-label="Builds">
        <TableHeader>
          <TableRow>
            <TableHead>Phase</TableHead>
            <TableHead>Commit</TableHead>
            <TableHead>Component</TableHead>
            <TableHead>Duration</TableHead>
            {canManage && <TableHead>Error</TableHead>}
            {canManage && <TableHead className="text-end">Actions</TableHead>}
          </TableRow>
        </TableHeader>
        <TableBody>
          {builds.map((build) => {
            const open = openId === build.id;
            const component = components.find(({ id }) => id === build.component);
            return (
              <TableRow key={build.id}>
                <TableCell>
                  <Badge variant={phaseVariants[build.phase]}>{phaseLabels[build.phase]}</Badge>
                </TableCell>
                <TableCell className="font-mono" title={build.commit}>
                  {build.commit.slice(0, 12)}
                </TableCell>
                <TableCell>{component?.name ?? build.repository}</TableCell>
                <TableCell>{formatDuration(build, now)}</TableCell>
                {canManage && (
                  <TableCell className="max-w-xs">
                    {build.error && (
                      <p className="text-destructive line-clamp-3 break-words whitespace-pre-wrap">
                        {build.error}
                      </p>
                    )}
                  </TableCell>
                )}
                {canManage && (
                  <TableCell>
                    <div className="flex justify-end gap-2">
                      <Button
                        size="sm"
                        variant="outline"
                        aria-expanded={open}
                        onClick={() => setOpenId(open ? null : build.id)}
                      >
                        {open ? "Hide log" : "Log"}
                      </Button>
                      {build.phase === "failed" && (
                        <Button
                          size="sm"
                          variant="outline"
                          disabled={retry.isPending}
                          onClick={() => retry.mutate(build.id)}
                        >
                          Retry
                        </Button>
                      )}
                    </div>
                  </TableCell>
                )}
              </TableRow>
            );
          })}
        </TableBody>
      </Table>
      {opened && (
        <section className="grid min-w-0 gap-2">
          <h3 className="text-sm font-medium">
            Log of {opened.commit.slice(0, 12)} · {phaseLabels[opened.phase]}
          </h3>
          <BuildLog
            // A retry rewrites the log from the start: follow it again from offset 0.
            key={`${opened.id}:${opened.startedAt ?? "queued"}`}
            applicationId={applicationId}
            buildId={opened.id}
          />
        </section>
      )}
    </div>
  );
}

/** The current time, updated every second while `ticking`. */
function useNow(ticking: boolean) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!ticking) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [ticking]);
  return now;
}

function formatDuration(build: Build, now: number) {
  if (!build.startedAt || (!build.finishedAt && build.phase !== "building")) return "";
  const end = build.finishedAt ? Date.parse(build.finishedAt) : now;
  const seconds = Math.max(0, Math.round((end - Date.parse(build.startedAt)) / 1000));
  const minutes = Math.floor(seconds / 60);
  return minutes > 0 ? `${minutes} min ${seconds % 60} s` : `${seconds} s`;
}
