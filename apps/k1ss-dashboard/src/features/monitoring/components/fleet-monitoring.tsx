import { Button } from "@k1ss/components/button";
import { NativeSelect, NativeSelectOption } from "@k1ss/components/native-select";
import { useQuery } from "@tanstack/react-query";
import { useState } from "react";

import { RequestError } from "../../auth/components/forms";
import { useIdentity } from "../../auth/hooks/identity";
import { inventoryQuery } from "../../fleet/api";
import { historyQuery } from "../api";
import { rangeSchema, ranges } from "../schemas";
import type { Range } from "../schemas";
import { MetricPanels } from "./metric-panels";

const rangeLabels: Record<Range, string> = {
  "1h": "Last hour",
  "6h": "Last 6 hours",
  "24h": "Last 24 hours",
  "7d": "Last 7 days",
};

export function FleetMonitoring() {
  const { session } = useIdentity();
  const fleet = useQuery(inventoryQuery(session.id));
  const [machine, setMachine] = useState("");
  const [range, setRange] = useState<Range>("1h");
  const nodes = fleet.data?.nodes ?? [];
  const selected =
    nodes.find(({ id }) => id === machine) ??
    nodes.find(({ roles }) => roles.includes("controller")) ??
    nodes[0];

  return (
    <section className="grid min-w-0 gap-5 px-4 pb-8 sm:px-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h1 className="text-2xl font-semibold tracking-tight">Fleet Monitoring</h1>
        {selected && (
          <div className="flex min-w-0 flex-wrap gap-2">
            <NativeSelect
              aria-label="Machine"
              className="max-w-64"
              value={selected.id}
              onChange={(event) => setMachine(event.target.value)}
            >
              {nodes.map(({ id, name, hostname, revoked }) => (
                <NativeSelectOption key={id} value={id}>
                  {name} · {hostname}
                  {revoked ? " (revoked)" : ""}
                </NativeSelectOption>
              ))}
            </NativeSelect>
            <NativeSelect
              aria-label="Time range"
              value={range}
              onChange={(event) => setRange(rangeSchema.parse(event.target.value))}
            >
              {ranges.map((range) => (
                <NativeSelectOption key={range} value={range}>
                  {rangeLabels[range]}
                </NativeSelectOption>
              ))}
            </NativeSelect>
          </div>
        )}
      </div>
      {fleet.isPending && (
        <p role="status" className="text-muted-foreground text-sm">
          Loading machines…
        </p>
      )}
      {fleet.isError && <QueryError error={fleet.error} retry={() => void fleet.refetch()} />}
      {fleet.isSuccess && !selected && (
        <p className="text-muted-foreground rounded-xl border p-6 text-sm">
          Enroll a machine in Fleet to start collecting metrics.
        </p>
      )}
      {selected && (
        <MachineHistory
          key={selected.id}
          sessionId={session.id}
          nodeId={selected.id}
          range={range}
        />
      )}
    </section>
  );
}

function MachineHistory({
  sessionId,
  nodeId,
  range,
}: {
  sessionId: string;
  nodeId: string;
  range: Range;
}) {
  const history = useQuery(historyQuery(sessionId, nodeId, range));
  if (history.isPending)
    return (
      <p role="status" className="text-muted-foreground text-sm">
        Loading metrics…
      </p>
    );
  if (history.isError)
    return <QueryError error={history.error} retry={() => void history.refetch()} />;
  return <MetricPanels history={history.data} range={range} />;
}

function QueryError({ error, retry }: { error: Error; retry: () => void }) {
  return (
    <div className="grid justify-items-start gap-3">
      <RequestError error={error} />
      <Button type="button" variant="outline" onClick={retry}>
        Try again
      </Button>
    </div>
  );
}
