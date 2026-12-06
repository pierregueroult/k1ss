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
import { ExportKubeconfig } from "./export-kubeconfig";
import { KubernetesInventory } from "./kubernetes-inventory";
import { RemoveWorker } from "./remove-worker";

const removalLabels = {
  drain: "Draining",
  stop: "Preserving local data",
  forget: "Removing from Kubernetes",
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
  const removing = cluster.workerRemovals.length > 0;
  const ready = !removing && cluster.nodes.every(({ ready }) => ready);
  const attention = failed || cluster.workerRemovals.some(({ error }) => error);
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
              : removing
                ? "Removing worker"
                : ready
                  ? "Ready"
                  : "Provisioning"}
          </Badge>
        </div>
        <p className="text-muted-foreground text-sm">Standard · K3s {cluster.version}</p>
      </CardHeader>
      <CardContent className="grid gap-3">
        <dl className="flex flex-wrap gap-4 text-xs">
          <div className="grid gap-1">
            <dt className="text-muted-foreground">Pods</dt>
            <dd className="font-mono">{cluster.podCidr}</dd>
          </div>
          <div className="grid gap-1">
            <dt className="text-muted-foreground">Services</dt>
            <dd className="font-mono">{cluster.serviceCidr}</dd>
          </div>
        </dl>
        <Table aria-label={`Machines in ${cluster.name}`}>
          <TableHeader>
            <TableRow>
              <TableHead>Machine</TableHead>
              <TableHead>Role</TableHead>
              <TableHead>State</TableHead>
              {canManage && <TableHead className="text-end">Actions</TableHead>}
            </TableRow>
          </TableHeader>
          <TableBody>
            {cluster.nodes.map((node) => {
              const removal = cluster.workerRemovals.find(({ nodeId }) => nodeId === node.id);
              return (
                <TableRow key={node.id}>
                  <TableCell className="font-medium">{node.name}</TableCell>
                  <TableCell>{node.role === "server" ? "Server" : "Worker"}</TableCell>
                  <TableCell>
                    <span>
                      {removal
                        ? removal.error
                          ? "Removal paused"
                          : removalLabels[removal.stage]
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
                  {canManage && (
                    <TableCell className="text-end">
                      {node.role === "worker" &&
                        node.phase === "installed" &&
                        (!removal || removal.error) && (
                          <RemoveWorker
                            clusterId={cluster.id}
                            nodeId={node.id}
                            name={node.name}
                            retry={Boolean(removal)}
                          />
                        )}
                    </TableCell>
                  )}
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
        {canManage && server?.ready && cluster.nodes.length === 1 && workers.length > 0 && (
          <AddWorker clusterId={cluster.id} machines={workers} />
        )}
        {canManage && cluster.inventoryFresh && cluster.inventory?.apiReady && (
          <ExportKubeconfig clusterId={cluster.id} />
        )}
        <KubernetesInventory cluster={cluster} canManage={canManage} />
        <RequestError error={retry.error} />
        {canManage && failed && (
          <Button
            className="justify-self-start"
            variant="outline"
            disabled={retry.isPending}
            onClick={() => retry.mutate()}
          >
            Retry failed steps
          </Button>
        )}
      </CardContent>
    </Card>
  );
}
