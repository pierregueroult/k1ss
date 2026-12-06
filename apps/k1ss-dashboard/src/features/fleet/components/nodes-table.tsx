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

export function NodesTable({
  nodes,
  sites,
  canManage,
}: {
  nodes: FleetNode[];
  sites: FleetSite[];
  canManage: boolean;
}) {
  return (
    <div className="min-w-0 rounded-xl border">
      <Table aria-label="Fleet machines">
        <TableHeader>
          <TableRow>
            <TableHead>Machine</TableHead>
            <TableHead>Site</TableHead>
            <TableHead>Private IP</TableHead>
            <TableHead>Roles</TableHead>
            {canManage && <TableHead className="text-end">Actions</TableHead>}
          </TableRow>
        </TableHeader>
        <TableBody>
          {nodes.length === 0 && (
            <TableRow>
              <TableCell
                colSpan={canManage ? 5 : 4}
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
                </div>
              </TableCell>
              {canManage && (
                <TableCell>
                  <div className="flex justify-end gap-1">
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
