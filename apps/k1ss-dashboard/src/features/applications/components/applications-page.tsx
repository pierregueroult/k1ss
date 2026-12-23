import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@k1ss/components/alert-dialog";
import { Button } from "@k1ss/components/button";
import { Card, CardContent, CardHeader, CardTitle } from "@k1ss/components/card";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";

import { RequestError } from "../../auth/components/forms";
import { useIdentity } from "../../auth/hooks/identity";
import { clustersQuery } from "../../clusters/api";
import { domainsQuery } from "../../domains/api";
import {
  applicationsApi,
  applicationsQuery,
  buildsQuery,
  deploymentsQuery,
  environmentStatesQuery,
  revisionsQuery,
  routesQuery,
  secretsQuery,
} from "../api";
import { passwordSecretIds } from "../databases";
import type { Configuration, Revision } from "../schemas";
import { ApplicationForm } from "./application-form";
import { ApplicationGraph } from "./application-graph";
import { ApplicationObservability } from "./application-observability";
import { ApplicationSecrets } from "./application-secrets";
import { BuildList } from "./build-list";
import { ReleaseHistory } from "./release-history";
import { RouteStatus } from "./route-status";

export function ApplicationsPage() {
  const { session, user } = useIdentity();
  const canManage = user.role === "owner" || user.role === "admin";
  const client = useQueryClient();
  const query = applicationsQuery(session.id);
  const applications = useQuery(query);
  const clusters = useQuery({ ...clustersQuery(session.id), refetchInterval: false });
  const [selectedId, setSelectedId] = useState("");
  const [editing, setEditing] = useState<Revision | "new" | null>(null);
  const [deleting, setDeleting] = useState(false);
  const domains = useQuery({ ...domainsQuery(session.id), enabled: Boolean(editing) });
  const selected = applications.data?.find(({ applicationId }) => applicationId === selectedId);
  const history = useQuery(revisionsQuery(session.id, selected?.applicationId ?? ""));
  const deploymentOptions = deploymentsQuery(session.id, selected?.applicationId ?? "");
  const deployments = useQuery(deploymentOptions);
  const secretOptions = secretsQuery(session.id, selected?.applicationId ?? "", canManage);
  const secrets = useQuery(secretOptions);
  const statesOptions = environmentStatesQuery(session.id, selected?.applicationId ?? "");
  const states = useQuery(statesOptions);
  // A running operation may queue builds: watch the list closely meanwhile.
  const operating =
    states.data?.some(({ phase }) => phase && phase !== "succeeded" && phase !== "failed") ?? false;
  const buildOptions = buildsQuery(
    session.id,
    selected?.configuration.components.some(({ git }) => git) ? selected.applicationId : "",
    operating,
  );
  const builds = useQuery(buildOptions);
  const refreshOperations = async () => {
    await Promise.all([
      client.invalidateQueries({ queryKey: deploymentOptions.queryKey }),
      client.invalidateQueries({ queryKey: statesOptions.queryKey }),
      client.invalidateQueries({ queryKey: buildOptions.queryKey }),
    ]);
  };
  const deploy = useMutation({
    mutationFn: ({ revision, environmentId }: { revision: Revision; environmentId: string }) =>
      applicationsApi.deploy(revision, environmentId),
    onSuccess: refreshOperations,
  });
  const changeState = useMutation({
    mutationFn: ({
      id,
      environmentId,
      suspended,
    }: {
      id: string;
      environmentId: string;
      suspended: boolean;
    }) => applicationsApi.changeState(id, environmentId, suspended),
    onSuccess: refreshOperations,
  });
  const retry = useMutation({
    mutationFn: ({
      id,
      environmentId,
      operationId,
    }: {
      id: string;
      environmentId: string;
      operationId: string;
    }) => applicationsApi.retry(id, environmentId, operationId),
    onSuccess: refreshOperations,
  });
  const operationPending = deploy.isPending || changeState.isPending || retry.isPending;

  const save = useMutation({
    mutationFn: (draft: Configuration) =>
      applicationsApi.save(draft, editing === "new" ? undefined : (editing ?? undefined)),
    onSuccess: async (revision) => {
      await client.invalidateQueries({ queryKey: query.queryKey });
      // Saving a Git application may queue builds while the list polls slowly.
      void client.invalidateQueries({
        queryKey: buildsQuery(session.id, revision.applicationId).queryKey,
      });
      void client.invalidateQueries({
        queryKey: routesQuery(session.id, revision.applicationId).queryKey,
      });
      setSelectedId(revision.applicationId);
      setEditing(null);
    },
  });
  const remove = useMutation({
    mutationFn: applicationsApi.remove,
    onSuccess: async () => {
      await client.invalidateQueries({ queryKey: query.queryKey });
      setDeleting(false);
      setSelectedId("");
    },
  });

  function edit(value: Revision | "new" | null) {
    save.reset();
    setEditing(value);
  }

  return (
    <div className="space-y-5 p-4 md:p-6">
      <div className="flex items-center justify-between gap-3">
        <h1 className="text-xl font-semibold">Applications</h1>
        {canManage && !editing && <Button onClick={() => edit("new")}>New application</Button>}
      </div>
      <RequestError error={applications.error} />
      {editing ? (
        <Card>
          <CardHeader>
            <CardTitle>{editing === "new" ? "New application" : "Edit configuration"}</CardTitle>
          </CardHeader>
          <CardContent className="space-y-4">
            <RequestError error={clusters.error ?? domains.error} />
            <ApplicationForm
              revision={editing === "new" ? undefined : editing}
              clusters={clusters.data?.clusters ?? []}
              busy={save.isPending}
              secrets={editing === "new" ? [] : (secrets.data ?? [])}
              domains={domains.data ?? []}
              error={save.error}
              onSave={save.mutate}
              onCancel={() => edit(null)}
            />
          </CardContent>
        </Card>
      ) : (
        <div className="grid gap-4 lg:grid-cols-[16rem_minmax(0,1fr)]">
          <Card>
            <CardContent className="grid gap-2">
              {applications.isPending && (
                <p className="text-muted-foreground text-sm">Loading applications…</p>
              )}
              {applications.data?.length === 0 && (
                <p className="text-muted-foreground text-sm">No applications yet.</p>
              )}
              {applications.data?.map((application) => (
                <Button
                  key={application.applicationId}
                  className="justify-start"
                  variant={selectedId === application.applicationId ? "secondary" : "ghost"}
                  aria-pressed={selectedId === application.applicationId}
                  onClick={() => setSelectedId(application.applicationId)}
                >
                  <span className="truncate">{application.configuration.name}</span>
                </Button>
              ))}
            </CardContent>
          </Card>
          {selected && (
            <Card>
              <CardHeader>
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <CardTitle>{selected.configuration.name}</CardTitle>
                  {canManage && (
                    <div className="flex gap-2">
                      <Button variant="outline" onClick={() => edit(selected)}>
                        Edit
                      </Button>
                      <AlertDialog open={deleting} onOpenChange={setDeleting}>
                        <AlertDialogTrigger
                          render={<Button variant="destructive" />}
                          onClick={() => remove.reset()}
                        >
                          Delete
                        </AlertDialogTrigger>
                        <AlertDialogContent>
                          <AlertDialogHeader>
                            <AlertDialogTitle>
                              Delete {selected.configuration.name}?
                            </AlertDialogTitle>
                            <AlertDialogDescription>
                              This removes its configuration and revision history.
                            </AlertDialogDescription>
                          </AlertDialogHeader>
                          <RequestError error={remove.error} />
                          <AlertDialogFooter>
                            <AlertDialogCancel disabled={remove.isPending}>
                              Cancel
                            </AlertDialogCancel>
                            <Button
                              variant="destructive"
                              disabled={remove.isPending}
                              onClick={() => remove.mutate(selected)}
                            >
                              Delete application
                            </Button>
                          </AlertDialogFooter>
                        </AlertDialogContent>
                      </AlertDialog>
                    </div>
                  )}
                </div>
              </CardHeader>
              <CardContent className="space-y-4 text-sm">
                {selected.configuration.description && <p>{selected.configuration.description}</p>}
                <section>
                  <h2 className="font-medium">Components</h2>
                  <ul className="space-y-1">
                    {selected.configuration.components.map((component) => (
                      <li key={component.id}>
                        {component.name} · {component.kind} · {component.replicas} replicas
                        {component.image && ` · ${component.image}`}
                      </li>
                    ))}
                  </ul>
                </section>
                {selected.configuration.volumes.length > 0 && (
                  <section>
                    <h2 className="font-medium">Persistent volumes</h2>
                    <ul className="space-y-1">
                      {selected.configuration.volumes.map((volume) => {
                        const component = selected.configuration.components.find(
                          ({ id }) => id === volume.mount?.componentId,
                        );
                        return (
                          <li key={volume.id}>
                            {volume.name} · {volume.sizeMib} MiB ·{" "}
                            {volume.mount
                              ? `${component?.name} · ${volume.mount.path}`
                              : "Detached"}
                          </li>
                        );
                      })}
                    </ul>
                  </section>
                )}
                <section>
                  <h2 className="font-medium">Environments</h2>
                  <ul className="space-y-1">
                    {selected.configuration.environments.map((environment) => {
                      const runtime = states.data?.find(
                        ({ environmentId }) => environmentId === environment.id,
                      );
                      const idle =
                        !runtime?.phase ||
                        runtime.phase === "succeeded" ||
                        runtime.phase === "failed";
                      return (
                        <li key={environment.id}>
                          {environment.name} ·{" "}
                          {clusters.data?.clusters.find(({ id }) => id === environment.clusterId)
                            ?.name ?? environment.clusterId}{" "}
                          · {environment.namespace}
                          {runtime && (
                            <span className="text-muted-foreground ml-2">
                              {runtime.suspended ? "Desired: Suspended" : "Desired: Running"}
                            </span>
                          )}
                          {canManage && runtime && (
                            <span className="ml-2 inline-flex flex-wrap gap-2">
                              <Button
                                size="sm"
                                variant="outline"
                                disabled={operationPending || !idle || runtime.suspended}
                                onClick={() =>
                                  deploy.mutate({
                                    revision: selected,
                                    environmentId: environment.id,
                                  })
                                }
                              >
                                Deploy {environment.name}
                              </Button>
                              {runtime.releaseId && runtime.phase === "succeeded" && (
                                <Button
                                  size="sm"
                                  variant="outline"
                                  disabled={operationPending}
                                  onClick={() =>
                                    changeState.mutate({
                                      id: selected.applicationId,
                                      environmentId: environment.id,
                                      suspended: !runtime.suspended,
                                    })
                                  }
                                >
                                  {runtime.suspended ? "Resume" : "Suspend"} {environment.name}
                                </Button>
                              )}
                              {runtime.operationId && runtime.phase === "failed" && (
                                <Button
                                  size="sm"
                                  variant="outline"
                                  disabled={operationPending}
                                  onClick={() =>
                                    runtime.operationId &&
                                    retry.mutate({
                                      id: selected.applicationId,
                                      environmentId: environment.id,
                                      operationId: runtime.operationId,
                                    })
                                  }
                                >
                                  Retry {environment.name}
                                </Button>
                              )}
                            </span>
                          )}
                          <ul className="text-muted-foreground pl-4">
                            {selected.configuration.components.map((component) => {
                              const override = environment.overrides[component.id];
                              return (
                                <li key={component.id}>
                                  {component.name} · {override?.replicas ?? component.replicas}{" "}
                                  replicas
                                  {(override?.image ?? component.image) &&
                                    ` · ${override?.image ?? component.image}`}
                                </li>
                              );
                            })}
                          </ul>
                          {selected.configuration.network.endpoints.length > 0 && (
                            <ul className="text-muted-foreground pl-4">
                              {selected.configuration.network.endpoints.map((endpoint) => (
                                <li key={endpoint.id} className="break-all">
                                  {endpoint.name} · endpoint-{endpoint.id.replaceAll("-", "")}.
                                  {environment.namespace}.svc.cluster.local:{endpoint.port}/
                                  {endpoint.protocol}
                                </li>
                              ))}
                            </ul>
                          )}
                        </li>
                      );
                    })}
                  </ul>
                </section>
                <RouteStatus
                  key={`routes-${selected.applicationId}`}
                  sessionId={session.id}
                  applicationId={selected.applicationId}
                  configuration={selected.configuration}
                />
                {canManage && (
                  <>
                    <RequestError error={secrets.error} />
                    <ApplicationSecrets
                      key={selected.applicationId}
                      applicationId={selected.applicationId}
                      environments={selected.configuration.environments}
                      databasePasswords={passwordSecretIds(selected.configuration)}
                      secrets={secrets.data ?? []}
                      onChange={() => client.invalidateQueries({ queryKey: query.queryKey })}
                    />
                  </>
                )}
                <section>
                  <h2 className="font-medium">Deployments</h2>
                  <RequestError
                    error={
                      deploy.error ??
                      changeState.error ??
                      retry.error ??
                      deployments.error ??
                      states.error
                    }
                  />
                  <ul className="space-y-2">
                    {deployments.data?.map((operation) => (
                      <li key={operation.id}>
                        {selected.configuration.environments.find(
                          ({ id }) => id === operation.environmentId,
                        )?.name ?? operation.environmentId}
                        {" · "}
                        {
                          {
                            deploy: "Deploy",
                            suspend: "Suspend",
                            resume: "Resume",
                            rollback: "Restore",
                          }[operation.action]
                        }
                        {" · Revision "}
                        {operation.revision}
                        {" · "}
                        {operation.phase}
                        {operation.error && <p className="text-destructive">{operation.error}</p>}
                        {operation.releaseId && (
                          <details className="text-muted-foreground">
                            <summary>Release images</summary>
                            {operation.images.map((image, index) => (
                              <p key={index} className="break-all">
                                {image}
                              </p>
                            ))}
                          </details>
                        )}
                      </li>
                    ))}
                  </ul>
                </section>
                {selected.configuration.components.some(({ git }) => git) && (
                  <section>
                    <h2 className="font-medium">Builds</h2>
                    <RequestError error={builds.error} />
                    {builds.data && (
                      <BuildList
                        key={selected.applicationId}
                        applicationId={selected.applicationId}
                        components={selected.configuration.components}
                        builds={builds.data}
                        canManage={canManage}
                      />
                    )}
                  </section>
                )}
                <ApplicationObservability
                  key={`observability-${selected.applicationId}`}
                  sessionId={session.id}
                  applicationId={selected.applicationId}
                  configuration={selected.configuration}
                  canReadLogs={canManage}
                />
                <ApplicationGraph
                  key={`graph-${selected.applicationId}`}
                  sessionId={session.id}
                  revision={selected}
                  canManage={canManage}
                />
                <ReleaseHistory
                  key={selected.applicationId}
                  sessionId={session.id}
                  applicationId={selected.applicationId}
                  environments={selected.configuration.environments}
                  states={states.data ?? []}
                  canManage={canManage}
                  onRestore={refreshOperations}
                />
                <section>
                  <h2 className="font-medium">Configuration history</h2>
                  <RequestError error={history.error} />
                  <ul className="space-y-1">
                    {history.data?.map((revision) => (
                      <li key={revision.number}>
                        Revision {revision.number} · {new Date(revision.createdAt).toLocaleString()}{" "}
                        · {revision.configuration.name}
                      </li>
                    ))}
                  </ul>
                </section>
              </CardContent>
            </Card>
          )}
        </div>
      )}
    </div>
  );
}
