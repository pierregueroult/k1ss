import { Badge } from "@k1ss/components/badge";

import type { FleetNode } from "../schemas";

function gapReason(state: FleetNode["updateState"]) {
  if (state?.state === "noRelease" || state?.state === "failed") return state.reason;
  return null;
}

export function NodeVersion({
  node,
  controllerVersion,
}: {
  node: Pick<FleetNode, "version" | "architecture" | "updateState" | "revoked">;
  controllerVersion: string;
}) {
  if (!node.version) {
    return <span className="text-muted-foreground text-xs">Unknown</span>;
  }
  // A revoked machine no longer connects: its gap is not worth a badge.
  const differs = !node.revoked && node.version !== controllerVersion;
  const reason = differs ? gapReason(node.updateState) : null;
  return (
    <div className="grid gap-1">
      <div className="flex flex-wrap items-center gap-1">
        <span className="font-mono text-xs">{node.version}</span>
        {node.architecture && (
          <span className="text-muted-foreground font-mono text-xs">{node.architecture}</span>
        )}
      </div>
      {differs && (
        <div className="flex flex-wrap items-center gap-1">
          {node.updateState?.state === "updating" ? (
            <Badge variant="secondary">Updating to {controllerVersion}</Badge>
          ) : (
            <Badge variant="destructive">Controller runs {controllerVersion}</Badge>
          )}
          {reason && <span className="text-muted-foreground text-xs">{reason}</span>}
        </div>
      )}
    </div>
  );
}
