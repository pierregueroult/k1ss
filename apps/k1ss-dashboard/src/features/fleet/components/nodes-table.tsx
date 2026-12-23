import { Badge } from "@k1ss/components/badge";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@k1ss/components/table";

import { fleetApi } from "../api";
import { nodeRoleLabels } from "../schemas";
import type { FleetNode, FleetSite } from "../schemas";
import { ConfirmAction } from "./confirm-action";
import { EditNode } from "./edit-node";
import { NodeNetworkMenu } from "./node-network-menu";
import { NodeVersion } from "./node-version";

function PublicAddress({ address }: { address: FleetNode["publicIpv4"] }) {
  if (!address) return null;
  return (
    <div className="flex flex-wrap items-center gap-1">
      <span className="font-mono text-xs">{address.address}</span>
      <Badge variant="outline">{address.source}</Badge>
    </div>
  );
}

export function NodesTable({
  nodes,
  sites,
  canManage,
  controllerVersion,
}: {
  nodes: FleetNode[];
  sites: FleetSite[];
  canManage: boolean;
  controllerVersion: string;
}) {
  return (
    <div className="min-w-0 rounded-xl border">
      <Table aria-label="Fleet machines">
        <TableHeader>
          <TableRow>
            <TableHead>Machine</TableHead>
            <TableHead>Site</TableHead>
            <TableHead>Private IP</TableHead>
            <TableHead>Public IP</TableHead>
            <TableHead>Version</TableHead>
            <TableHead>Roles</TableHead>
            {canManage && <TableHead className="text-end">Actions</TableHead>}
          </TableRow>
        </TableHeader>
        <TableBody>
          {nodes.length === 0 && (
            <TableRow>
              <TableCell
                colSpan={canManage ? 7 : 6}
                className="text-muted-foreground py-8 text-center"
              >
                No machines enrolled yet.
              </TableCell>
            </TableRow>
          )}
          {nodes.map((node) => (
            <TableRow key={node.id}>
              <TableCell>
                <div className="flex items-center gap-2">
                  <span className="font-medium">{node.name}</span>
                  {node.revoked && <Badge variant="outline">Revoked</Badge>}
                </div>
                <div className="text-muted-foreground text-xs">{node.hostname}</div>
              </TableCell>
              <TableCell>{node.site}</TableCell>
              <TableCell className="font-mono text-xs">{node.address ?? "—"}</TableCell>
              <TableCell>
                <div className="grid gap-1">
                  <PublicAddress address={node.publicIpv4} />
                  <PublicAddress address={node.publicIpv6} />
                  {!node.publicIpv4 && !node.publicIpv6 && (
                    <span className="text-muted-foreground text-xs">-</span>
                  )}
                </div>
              </TableCell>
              <TableCell>
                <NodeVersion node={node} controllerVersion={controllerVersion} />
              </TableCell>
              <TableCell>
                <div className="flex flex-wrap gap-1">
                  {node.roles.length === 0 ? (
                    <Badge variant="outline">Agent</Badge>
                  ) : (
                    node.roles.map((role) => (
                      <Badge key={role} variant="outline">
                        {nodeRoleLabels[role]}
                      </Badge>
                    ))
                  )}
                  {node.applicationPlacement === "allow" && (
                    <Badge variant="secondary">Runs applications</Badge>
                  )}
                </div>
              </TableCell>
              {canManage && (
                <TableCell>
                  <div className="flex justify-end gap-1">
                    {!node.revoked && <NodeNetworkMenu node={node} />}
                    <EditNode node={node} sites={sites} />
                    {!node.revoked && !node.roles.includes("controller") && (
                      <ConfirmAction
                        label="Revoke"
                        subject={node.name}
                        description="This removes the machine’s WireGuard access. Its record stays in the fleet."
                        action={() => fleetApi.revokeNode(node.id)}
                      />
                    )}
                  </div>
                </TableCell>
              )}
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </div>
  );
}
