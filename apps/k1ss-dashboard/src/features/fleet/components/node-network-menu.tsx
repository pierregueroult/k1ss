import { Button } from "@k1ss/components/button";
import { Label } from "@k1ss/components/label";
import { Popover, PopoverContent, PopoverTrigger } from "@k1ss/components/popover";
import { Switch } from "@k1ss/components/switch";
import { useId, useState } from "react";

import { RequestError } from "../../auth/components/forms";
import { fleetApi } from "../api";
import { useFleetMutation } from "../hooks/mutation";
import type { FleetNode } from "../schemas";
import { PublicAddressDialog } from "./public-address-dialog";

export function NodeNetworkMenu({ node }: { node: FleetNode }) {
  const [addressOpen, setAddressOpen] = useState(false);
  const gatewayId = useId();
  const placementId = useId();
  const isGateway = node.roles.includes("gateway");
  const canPlace = isGateway || node.roles.includes("controller");
  const gateway = useFleetMutation(
    (enabled: boolean) => fleetApi.setGatewayRole(node.id, enabled),
    () => undefined,
  );
  const placement = useFleetMutation(
    (enabled: boolean) => fleetApi.setPlacement(node.id, enabled ? "allow" : "auto"),
    () => undefined,
  );
  const busy = gateway.isPending || placement.isPending;

  return (
    <>
      <Popover>
        <PopoverTrigger
          render={
            <Button
              type="button"
              variant="ghost"
              size="sm"
              aria-label={`Network settings for ${node.name}`}
            />
          }
        >
          Network
        </PopoverTrigger>
        <PopoverContent align="end" className="grid w-72 gap-3">
          <div className="flex items-center justify-between gap-3">
            <Label htmlFor={gatewayId}>Public entry</Label>
            <Switch
              id={gatewayId}
              checked={isGateway}
              disabled={busy}
              onCheckedChange={(checked) => {
                gateway.reset();
                gateway.mutate(checked);
              }}
            />
          </div>
          {canPlace && (
            <div className="flex items-center justify-between gap-3">
              <Label htmlFor={placementId}>Accept applications</Label>
              <Switch
                id={placementId}
                checked={node.applicationPlacement === "allow"}
                disabled={busy}
                onCheckedChange={(checked) => {
                  placement.reset();
                  placement.mutate(checked);
                }}
              />
            </div>
          )}
          <RequestError error={gateway.error ?? placement.error} />
          <Button type="button" variant="outline" size="sm" onClick={() => setAddressOpen(true)}>
            Edit public address
          </Button>
        </PopoverContent>
      </Popover>
      <PublicAddressDialog node={node} open={addressOpen} onOpenChange={setAddressOpen} />
    </>
  );
}
