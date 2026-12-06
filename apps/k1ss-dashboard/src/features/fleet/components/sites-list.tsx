import { Badge } from "@k1ss/components/badge";

import { fleetApi } from "../api";
import type { FleetNode, FleetSite } from "../schemas";
import { ConfirmAction } from "./confirm-action";
import { NameDialog } from "./name-dialog";

export function SitesList({
  sites,
  nodes,
  canManage,
}: {
  sites: FleetSite[];
  nodes: FleetNode[];
  canManage: boolean;
}) {
  const totals = new Map<string, number>();
  for (const node of nodes) totals.set(node.siteId, (totals.get(node.siteId) ?? 0) + 1);

  return (
    <section aria-labelledby="fleet-sites" className="grid min-w-0 content-start gap-3">
      <div className="flex min-h-8 flex-wrap items-center justify-between gap-2">
        <h2 id="fleet-sites" className="text-base font-semibold">
          Sites
        </h2>
        {canManage && (
          <NameDialog
            label="Add site"
            title="Add a site"
            description="Create a location for machines in this fleet."
            action={fleetApi.createSite}
          />
        )}
      </div>
      {sites.length === 0 ? (
        <p className="text-muted-foreground rounded-xl border p-4 text-sm">No sites yet.</p>
      ) : (
        <ul className="divide-y rounded-xl border">
          {sites.map((site) => {
            const total = totals.get(site.id) ?? 0;
            return (
              <li key={site.id} className="grid gap-2 p-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="min-w-0 text-sm font-medium wrap-anywhere">{site.name}</span>
                  <Badge variant="outline">
                    {total} {total === 1 ? "machine" : "machines"}
                  </Badge>
                </div>
                {canManage && (
                  <div className="flex flex-wrap gap-1">
                    <NameDialog
                      label="Rename"
                      title={`Rename ${site.name}`}
                      description="Update the site name."
                      initial={site.name}
                      action={(input) => fleetApi.renameSite(site.id, input)}
                    />
                    {total === 0 && (
                      <ConfirmAction
                        label="Delete"
                        subject={site.name}
                        description="This removes the site and invalidates its unused enrollment tokens."
                        action={() => fleetApi.deleteSite(site.id)}
                      />
                    )}
                  </div>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}
