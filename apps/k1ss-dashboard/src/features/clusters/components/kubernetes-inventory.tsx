import { Badge } from "@k1ss/components/badge";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@k1ss/components/table";

import { formatBytes, formatNumber } from "../../monitoring/format";
import type { Summary } from "../schemas";
import { Namespaces } from "./namespaces";

export function KubernetesInventory({
  cluster,
  canManage,
}: {
  cluster: Summary;
  canManage: boolean;
}) {
  const snapshot = cluster.inventory;
  if (!snapshot) return null;
  const fresh = cluster.inventoryFresh;
  const available = fresh && snapshot.apiReady;

  return (
    <details className="min-w-0 rounded-lg border p-3" open>
      <summary className="cursor-pointer text-sm font-medium">
        Kubernetes{" "}
        <Badge className="ml-1" variant={available ? "default" : "outline"}>
          {!fresh ? "Stale" : snapshot.apiReady ? "API ready" : "API unavailable"}
        </Badge>
      </summary>
      <div className="grid gap-4 pt-3">
        {snapshot.nodes.length > 0 && (
          <section aria-label="Kubernetes inventory" className="grid min-w-0 gap-2">
            <h3 className="text-sm font-semibold">Kubernetes nodes</h3>
            <p className="text-muted-foreground text-xs">
              Usage / allocatable / capacity.{" "}
              {snapshot.metricsAvailable
                ? "Usage from Metrics Server."
                : "Metrics Server unavailable."}
            </p>
            <Table aria-label="Kubernetes node resources">
              <TableHeader>
                <TableRow>
                  <TableHead>Node</TableHead>
                  <TableHead>CPU</TableHead>
                  <TableHead>Memory</TableHead>
                  <TableHead>Pods</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {snapshot.nodes.map((node) => (
                  <TableRow key={node.name}>
                    <TableCell>
                      <p className="font-medium">{node.name}</p>
                      <p className="text-muted-foreground text-xs">
                        {node.address ?? "—"} · {node.version}
                      </p>
                      <p className="text-muted-foreground text-xs">
                        {node.ready ? "Ready" : "Not ready"}
                        {node.unschedulable ? " · Unschedulable" : ""}
                      </p>
                    </TableCell>
                    <TableCell>
                      {[node.usage?.cpu, node.allocatable.cpu, node.capacity.cpu]
                        .map(cpu)
                        .join(" / ")}
                    </TableCell>
                    <TableCell>
                      {[node.usage?.memory, node.allocatable.memory, node.capacity.memory]
                        .map(memory)
                        .join(" / ")}
                    </TableCell>
                    <TableCell>
                      {node.allocatable.pods ?? "—"} / {node.capacity.pods ?? "—"}
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </section>
        )}
        {snapshot.podMetrics && snapshot.podMetrics.length > 0 && (
          <details className="min-w-0">
            <summary className="cursor-pointer text-sm font-semibold">Pod usage</summary>
            <div className="max-h-64 overflow-auto">
              <Table aria-label="Pod CPU and memory usage">
                <TableHeader>
                  <TableRow>
                    <TableHead>Pod</TableHead>
                    <TableHead>CPU</TableHead>
                    <TableHead>Memory</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {snapshot.podMetrics.map(({ namespace, name, cpuMillicores, memoryBytes }) => (
                    <TableRow key={`${namespace}/${name}`}>
                      <TableCell>
                        {name}
                        <p className="text-muted-foreground text-xs">{namespace}</p>
                      </TableCell>
                      <TableCell>{formatNumber(cpuMillicores)}m</TableCell>
                      <TableCell>{formatBytes(memoryBytes)}</TableCell>
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
            </div>
          </details>
        )}
        <details className="grid gap-2">
          <summary className="cursor-pointer text-sm font-medium">Recent Kubernetes events</summary>
          {snapshot.events?.length ? (
            <div className="overflow-x-auto">
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead>Last seen</TableHead>
                    <TableHead>Event</TableHead>
                    <TableHead>Resource</TableHead>
                    <TableHead>Message</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {snapshot.events.map((event) => (
                    <TableRow key={event.id}>
                      <TableCell>{new Date(event.lastSeen).toLocaleString()}</TableCell>
                      <TableCell>
                        {event.reason || event.kind}
                        {event.count > 1 ? ` (×${event.count})` : ""}
                        <p className="text-muted-foreground text-xs">{event.kind}</p>
                      </TableCell>
                      <TableCell>
                        {event.object}
                        <p className="text-muted-foreground text-xs">{event.namespace}</p>
                      </TableCell>
                      <TableCell className="whitespace-normal">{event.message}</TableCell>
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
            </div>
          ) : (
            <p className="text-muted-foreground text-sm">
              {snapshot.events ? "No recent events." : "Events unavailable."}
            </p>
          )}
        </details>
        <Namespaces cluster={cluster} canManage={canManage && available} />
      </div>
    </details>
  );
}

function cpu(value: string | null | undefined) {
  if (!value) return "—";
  const match = /^(\d+(?:\.\d+)?)([num]?)$/.exec(value);
  if (!match) return value;
  const scale: Record<string, number> = { n: 1e-9, u: 1e-6, m: 1e-3, "": 1 };
  const cores = Number(match[1]) * scale[match[2]];
  return cores < 1 ? `${formatNumber(cores * 1000)}m` : formatNumber(cores);
}

function memory(value: string | null | undefined) {
  if (!value) return "—";
  const match = /^(\d+(?:\.\d+)?)([KMGTPE]i)?$/.exec(value);
  if (!match) return value;
  const exponent = match[2] ? "KMGTPE".indexOf(match[2][0]) + 1 : 0;
  return formatBytes(Number(match[1]) * 1024 ** exponent);
}
