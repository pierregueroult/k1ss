import { Alert, AlertDescription } from "@k1ss/components/alert";
import { Badge } from "@k1ss/components/badge";
import { Button } from "@k1ss/components/button";
import { Card, CardContent, CardHeader, CardTitle } from "@k1ss/components/card";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@k1ss/components/table";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { RequestError } from "../../auth/components/forms";
import { useCheckSession, useIdentity } from "../../auth/hooks/identity";
import { inventoryQuery } from "../../fleet/api";
import type { FleetNode } from "../../fleet/schemas";
import { clustersApi, clustersQuery } from "../api";
import type { Summary } from "../schemas";
import { AddWorker } from "./add-worker";
import { CreateCluster } from "./create-cluster";
import { DeleteCluster } from "./delete-cluster";
import { ExportKubeconfig } from "./export-kubeconfig";
import { KubernetesInventory } from "./kubernetes-inventory";
import { NodeOperation } from "./node-operation";

const removalLabels = {
  drain: "Draining",
  stop: "Preserving local data",
  forget: "Removing from Kubernetes",
};

const builderLabels = {
  ready: "Ready",
  pending: "Starting",
  noWorker: "No worker node",
};

const labels = {
  queued: "Queued",
  provisioning: "Provisioning",
  installed: "Waiting for Kubernetes",
  failed: "Failed",
};

export function ClustersPage() {
  const { session, user } = useIdentity();
  const query = useQuery(clustersQuery(session.id));
  const canManage = user.role === "owner" || user.role === "admin";
  const fleet = useQuery({ ...inventoryQuery(session.id), enabled: canManage });
  const data = query.data;
  const assigned = new Set(data?.clusters.flatMap(({ nodes }) => nodes.map(({ id }) => id)) ?? []);
  const machines =
    fleet.data?.nodes.filter(
      ({ id, revoked, address }) => address && !revoked && !assigned.has(id),
    ) ?? [];

  return (
    <section className="grid min-w-0 gap-6 px-4 pb-8 sm:px-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h1 className="text-2xl font-semibold tracking-tight">Clusters</h1>
        {canManage && data?.provisioningAvailable && (
          <CreateCluster nodes={machines} version={data.version} />
        )}
      </div>
      {query.isPending && (
        <p role="status" className="text-muted-foreground text-sm">
          Loading clusters…
        </p>
      )}
      <RequestError error={query.error ?? fleet.error} />
      {data && data.clusters.length === 0 && (
        <p className="text-muted-foreground rounded-xl border p-5 text-sm">
          {canManage && !data.provisioningAvailable
            ? "Enable WireGuard to provision a cluster."
            : "No clusters yet."}
        </p>
      )}
      <div className="grid min-w-0 gap-4 xl:grid-cols-2">
        {data?.clusters.map((cluster) => (
          <ClusterCard
            key={cluster.id}
            cluster={cluster}
            canManage={canManage}
            machines={machines}
            fleetNodes={fleet.data?.nodes ?? []}
          />
        ))}
      </div>
    </section>
  );
}

function ClusterCard({
  cluster,
  canManage,
  machines,
  fleetNodes,
}: {
  cluster: Summary;
  canManage: boolean;
  machines: FleetNode[];
  fleetNodes: FleetNode[];
}) {
  const { session } = useIdentity();
  const client = useQueryClient();
  const checkSession = useCheckSession();
  const retry = useMutation({
    mutationFn: () => clustersApi.retry(cluster.id),
    onError: checkSession,
    onSuccess: () =>
      void client.invalidateQueries({ queryKey: clustersQuery(session.id).queryKey }),
  });
  const failed = cluster.nodes.some(({ phase }) => phase === "failed");
  const deleting = Boolean(cluster.deletionMode);
  const deletionFailed = cluster.nodes.some(({ deletionState }) => deletionState === "failed");
  const canEdit = canManage && !deleting;
  const removing = cluster.workerRemovals.length > 0;
  const ready = !deleting && !removing && cluster.nodes.every(({ ready }) => ready);
  const attention = deletionFailed || failed || cluster.workerRemovals.some(({ error }) => error);
  const server = cluster.nodes.find(({ role }) => role === "server");
  const serverAddress = fleetNodes.find(({ id }) => id === server?.id)?.address;
  const workers = machines.filter(
    ({ address }) => serverAddress === "10.77.0.1" || address === "10.77.0.1",
  );

  return (
    <Card className="min-w-0">
      <CardHeader>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <CardTitle>{cluster.name}</CardTitle>
          <Badge variant={ready ? "default" : "outline"}>
            {attention
              ? "Needs attention"
              : deleting
                ? "Deleting cluster"
                : removing
                  ? "Node maintenance"
                  : ready
                    ? "Ready"
                    : "Provisioning"}
          </Badge>
        </div>
        <p className="text-muted-foreground text-sm">Standard · K3s {cluster.version}</p>
      </CardHeader>
      <CardContent className="grid gap-3">
        {!cluster.reservation.active && cluster.reservation.reason === "noWorker" && (
          <Alert>
            <AlertDescription>
              Controller and gateway machines run applications because this cluster has no other
              machine.
            </AlertDescription>
          </Alert>
        )}
        {cluster.builder.phase === "noWorker" && (
          <Alert variant="destructive">
            <AlertDescription>
              No worker node can run the builder, so builds on this cluster fail. Add a ready
              machine that is not reserved for the controller or a gateway.
            </AlertDescription>
          </Alert>
        )}
        <dl className="flex flex-wrap gap-4 text-xs">
          <div className="grid gap-1">
            <dt className="text-muted-foreground">Pods</dt>
            <dd className="font-mono">{cluster.podCidr}</dd>
          </div>
          <div className="grid gap-1">
            <dt className="text-muted-foreground">Services</dt>
            <dd className="font-mono">{cluster.serviceCidr}</dd>
          </div>
          <div className="grid gap-1">
            <dt className="text-muted-foreground">Builder</dt>
            <dd>
              {builderLabels[cluster.builder.phase]}
              {cluster.builder.phase === "ready" &&
                cluster.builder.node &&
                ` on ${cluster.builder.node}`}
            </dd>
          </div>
        </dl>
        <Table aria-label={`Machines in ${cluster.name}`}>
          <TableHeader>
            <TableRow>
              <TableHead>Machine</TableHead>
              <TableHead>Role</TableHead>
              <TableHead>State</TableHead>
              {canEdit && <TableHead className="text-end">Actions</TableHead>}
            </TableRow>
          </TableHeader>
          <TableBody>
            {cluster.nodes.map((node) => {
              const removal = cluster.workerRemovals.find(({ nodeId }) => nodeId === node.id);
              const address = fleetNodes.find(({ id }) => id === node.id)?.address;
              const observed = cluster.inventory?.nodes.find((entry) => entry.address === address);
              const activeAction = removal?.action;
              const operations = [
                observed?.unschedulable ? "uncordon" : "cordon",
                "drain",
                ...(node.role === "worker" ? (["remove"] as const) : []),
              ] as const;
              return (
                <TableRow key={node.id}>
                  <TableCell className="font-medium">{node.name}</TableCell>
                  <TableCell>{node.role === "server" ? "Server" : "Worker"}</TableCell>
                  <TableCell>
                    <span>
                      {deleting
                        ? node.deletionState === "failed"
                          ? "Deletion paused"
                          : node.deletionState === "done"
                            ? "Completed"
                            : "Awaiting Agent"
                        : removal
                          ? removal.error
                            ? "Operation paused"
                            : removal.action === "remove"
                              ? removalLabels[removal.stage]
                              : `${removal.action} queued`
                          : node.ready
                            ? "Ready"
                            : labels[node.phase]}
                    </span>
                    {(removal?.error || node.error) && (
                      <p className="text-muted-foreground max-w-56 text-xs whitespace-normal">
                        {removal?.error || node.error}
                      </p>
                    )}
                  </TableCell>
                  {canEdit && (
                    <TableCell className="text-end">
                      {node.phase === "installed" &&
                        (!removal || removal.error) &&
                        operations
                          .filter((action) => activeAction !== "remove" || action === "remove")
                          .filter(
                            (action) =>
                              (observed && cluster.inventoryFresh) || action === activeAction,
                          )
                          .map((action) => (
                            <NodeOperation
                              key={action}
                              clusterId={cluster.id}
                              nodeId={node.id}
                              name={node.name}
                              action={action}
                              retry={activeAction === action}
                            />
                          ))}
                    </TableCell>
                  )}
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
        {canEdit && server?.ready && cluster.nodes.length === 1 && workers.length > 0 && (
          <AddWorker clusterId={cluster.id} machines={workers} />
        )}
        {canEdit && cluster.inventoryFresh && cluster.inventory?.apiReady && (
          <ExportKubeconfig clusterId={cluster.id} />
        )}
        <KubernetesInventory cluster={cluster} canManage={canEdit} />
        <RequestError error={retry.error} />
        {canEdit && failed && (
          <Button
            className="justify-self-start"
            variant="outline"
            disabled={retry.isPending}
            onClick={() => retry.mutate()}
          >
            Retry failed steps
          </Button>
        )}
        {canManage &&
          (deletionFailed ||
            (!deleting &&
              !removing &&
              cluster.nodes.every(({ phase }) => phase === "installed"))) && (
            <div className="justify-self-start">
              <DeleteCluster cluster={cluster} />
            </div>
          )}
      </CardContent>
    </Card>
  );
}
