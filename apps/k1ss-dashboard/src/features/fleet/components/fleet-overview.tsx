import { Button } from "@k1ss/components/button";
import { useQuery } from "@tanstack/react-query";

import { RequestError } from "../../auth/components/forms";
import { useIdentity } from "../../auth/hooks/identity";
import { fleetApi, inventoryQuery } from "../api";
import { EnrollmentDialog } from "./enrollment-dialog";
import { NameDialog } from "./name-dialog";
import { NodesTable } from "./nodes-table";
import { SitesList } from "./sites-list";

export function FleetOverview() {
  const { session, user } = useIdentity();
  const inventory = useQuery(inventoryQuery(session.id));
  const canManage = user.role === "owner" || user.role === "admin";
  const data = inventory.data;

  return (
    <section className="grid min-w-0 gap-6 px-4 pb-8 sm:px-6">
      <div className="flex flex-wrap items-center gap-3">
        <h1 className="text-2xl font-semibold tracking-tight">{data?.fleet.name ?? "Fleet"}</h1>
        {canManage && data && (
          <NameDialog
            label="Rename fleet"
            title="Rename fleet"
            description="Update the display name for this fleet."
            initial={data.fleet.name}
            action={fleetApi.rename}
          />
        )}
      </div>
      {inventory.isPending && (
        <p role="status" className="text-muted-foreground text-sm">
          Loading fleet…
        </p>
      )}
      {inventory.isError && (
        <div className="grid justify-items-start gap-3">
          <RequestError error={inventory.error} />
          <Button type="button" variant="outline" onClick={() => void inventory.refetch()}>
            Try again
          </Button>
        </div>
      )}
      {data && (
        <div className="grid min-w-0 items-start gap-6 xl:grid-cols-[minmax(0,1fr)_17rem]">
          <section aria-labelledby="fleet-machines" className="grid min-w-0 gap-3">
            <div className="flex min-h-8 flex-wrap items-center justify-between gap-2">
              <h2 id="fleet-machines" className="text-base font-semibold">
                Machines
              </h2>
              {canManage && data.enrollmentAvailable && data.sites.length > 0 && (
                <EnrollmentDialog sites={data.sites} />
              )}
            </div>
            <NodesTable
              nodes={data.nodes}
              sites={data.sites}
              canManage={canManage}
              controllerVersion={data.controllerVersion}
            />
          </section>
          <SitesList sites={data.sites} nodes={data.nodes} canManage={canManage} />
        </div>
      )}
    </section>
  );
}
