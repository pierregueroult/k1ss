import { Badge } from "@k1ss/components/badge";
import { Button } from "@k1ss/components/button";
import { useQuery } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { z } from "zod";

import { request } from "../../auth/api";
import { RequestError } from "../../auth/components/forms";
import type { Configuration } from "../schemas";

const observationsSchema = z.object({
  observedAt: z.number().nullable(),
  apiReady: z.boolean(),
  metricsAvailable: z.boolean(),
  livePodsAvailable: z.boolean(),
  metrics: z.array(
    z.object({ name: z.string(), cpuMillicores: z.number(), memoryBytes: z.number() }),
  ),
  events: z.array(
    z.object({
      id: z.string(),
      object: z.string(),
      reason: z.string(),
      message: z.string(),
      lastSeen: z.string(),
    }),
  ),
});
const podSchema = z.object({
  name: z.string(),
  componentId: z.uuid(),
  phase: z.string(),
  ready: z.boolean(),
  restarts: z.number(),
  containers: z.array(z.string()),
});
const logSchema = z.object({ text: z.string() });
const selectClass = "bg-background block h-9 w-full rounded-md border px-2";

type Props = {
  sessionId: string;
  applicationId: string;
  configuration: Configuration;
  canReadLogs: boolean;
};

export function ApplicationObservability({
  sessionId,
  applicationId,
  configuration,
  canReadLogs,
}: Props) {
  const environments = configuration.environments;
  const [environment, setEnvironment] = useState(environments[0]?.id ?? "");
  const selected = environments.find(({ id }) => id === environment) ?? environments[0];
  const [open, setOpen] = useState(false);
  return (
    <details className="space-y-3" onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary className="cursor-pointer font-medium">Observability</summary>
      {open && selected && (
        <>
          <label className="block max-w-72 space-y-1">
            Observe environment
            <select
              className={selectClass}
              value={selected.id}
              onChange={(event) => setEnvironment(event.target.value)}
            >
              {environments.map(({ id, name }) => (
                <option key={id} value={id}>
                  {name}
                </option>
              ))}
            </select>
          </label>
          <EnvironmentObservation
            key={selected.id}
            sessionId={sessionId}
            canReadLogs={canReadLogs}
            path={`/applications/${applicationId}/environments/${selected.id}`}
            components={configuration.components}
          />
        </>
      )}
      {open && !selected && (
        <p className="text-muted-foreground">Add an environment to view its observations.</p>
      )}
    </details>
  );
}

function EnvironmentObservation({
  sessionId,
  path,
  components,
  canReadLogs,
}: {
  sessionId: string;
  path: string;
  components: Configuration["components"];
  canReadLogs: boolean;
}) {
  const [pod, setPod] = useState("");
  const [container, setContainer] = useState("");
  const [previous, setPrevious] = useState(false);
  const [windowSeconds, setWindowSeconds] = useState("300");
  const [live, setLive] = useState(false);
  const [frame, setFrame] = useState("");
  const [streamError, setStreamError] = useState("");
  const observations = useQuery({
    queryKey: ["application-observations", sessionId, path],
    queryFn: ({ signal }) => request(path + "/observability", observationsSchema, { signal }),
    refetchInterval: 10000,
  });
  const pods = useQuery({
    queryKey: ["application-pods", sessionId, path],
    queryFn: ({ signal }) => request(path + "/pods", z.array(podSchema), { signal }),
    enabled: observations.data?.livePodsAvailable === true,
    refetchInterval: live ? false : 12000,
    refetchOnWindowFocus: !live,
  });
  const selectedPod = pods.data?.find(({ name }) => name === pod);
  const chosenContainer = selectedPod?.containers.includes(container)
    ? container
    : (selectedPod?.containers[0] ?? "");
  const selection = new URLSearchParams({
    pod,
    container: chosenContainer,
    previous: String(previous),
    sinceSeconds: windowSeconds,
  });
  const logPath = `${path}/logs?${selection}`;
  const livePath = `/api${path}/logs/stream?${selection}`;
  const logs = useQuery({
    queryKey: ["application-logs", sessionId, logPath],
    queryFn: ({ signal }) => request(logPath, logSchema, { signal }),
    enabled: canReadLogs && !!chosenContainer && !live,
    gcTime: 0,
    refetchOnWindowFocus: false,
  });

  useEffect(() => {
    if (!live || !canReadLogs || !chosenContainer) return;
    const source = new EventSource(livePath);
    source.addEventListener("logs", (event: MessageEvent<string>) => {
      const decoded = logSchema.safeParse(JSON.parse(event.data));
      if (decoded.success) {
        setFrame(decoded.data.text);
        setStreamError("");
      }
    });
    source.addEventListener("unavailable", () =>
      setStreamError("Log window unavailable. Waiting to reconnect."),
    );
    return () => source.close();
  }, [live, livePath, canReadLogs, chosenContainer]);

  return (
    <div className="space-y-4">
      <RequestError error={observations.error ?? pods.error} />
      {observations.data && (
        <div className="flex flex-wrap gap-2">
          <Badge variant="outline">
            {observations.data.apiReady ? "Kubernetes API ready" : "Kubernetes API unavailable"}
          </Badge>
          {observations.data.observedAt !== null && (
            <span className="text-muted-foreground">
              Observed {new Date(observations.data.observedAt * 1000).toLocaleTimeString()}
            </span>
          )}
        </div>
      )}
      <section>
        <h3 className="font-medium">Pods</h3>
        {pods.data?.length === 0 && <p className="text-muted-foreground">No managed pods.</p>}
        <ul className="space-y-1">
          {pods.data?.map((pod) => {
            const metric = observations.data?.metrics.find(({ name }) => name === pod.name);
            return (
              <li key={pod.name}>
                {components.find(({ id }) => id === pod.componentId)?.name ?? pod.name} ·{" "}
                {pod.ready ? "Ready" : pod.phase} · {pod.restarts} restarts
                {metric &&
                  ` · ${Math.round(metric.cpuMillicores)} mCPU · ${Math.round(metric.memoryBytes / 1048576)} MiB`}
              </li>
            );
          })}
          {!pods.data &&
            observations.data?.metrics.map((metric) => (
              <li key={metric.name}>
                {metric.name} · {Math.round(metric.cpuMillicores)} mCPU ·{" "}
                {Math.round(metric.memoryBytes / 1048576)} MiB
              </li>
            ))}
        </ul>
      </section>
      <section>
        <h3 className="font-medium">Kubernetes events</h3>
        {observations.data?.events.length === 0 && (
          <p className="text-muted-foreground">No recent events.</p>
        )}
        <ul className="space-y-1">
          {observations.data?.events.map((event) => (
            <li key={event.id}>
              {event.reason} · {event.object} · {event.message}
            </li>
          ))}
        </ul>
      </section>
      {canReadLogs && observations.data?.livePodsAvailable && (
        <section className="space-y-2">
          <h3 className="font-medium">Runtime logs</h3>
          <div className="grid gap-2 md:grid-cols-4">
            <label className="space-y-1">
              Log pod
              <select
                className={selectClass}
                value={pod}
                onChange={(event) => {
                  setPod(event.target.value);
                  setContainer("");
                  setFrame("");
                }}
              >
                <option value="">Select a pod</option>
                {pods.data?.map(({ name }) => (
                  <option key={name}>{name}</option>
                ))}
              </select>
            </label>
            <label className="space-y-1">
              Container
              <select
                className={selectClass}
                value={chosenContainer}
                onChange={(event) => {
                  setContainer(event.target.value);
                  setFrame("");
                }}
              >
                {selectedPod?.containers.map((name) => (
                  <option key={name}>{name}</option>
                ))}
              </select>
            </label>
            <label className="space-y-1">
              Time window
              <select
                className={selectClass}
                value={windowSeconds}
                onChange={(event) => {
                  setWindowSeconds(event.target.value);
                  setFrame("");
                }}
              >
                <option value="300">5 minutes</option>
                <option value="3600">1 hour</option>
                <option value="86400">24 hours</option>
              </select>
            </label>
            <label className="flex items-center gap-2">
              <input
                type="checkbox"
                checked={previous}
                onChange={(event) => {
                  setPrevious(event.target.checked);
                  setFrame("");
                }}
              />
              Previous container
            </label>
          </div>
          <Button
            size="sm"
            variant="outline"
            disabled={!chosenContainer}
            onClick={() => {
              setLive(!live);
              setStreamError("");
            }}
          >
            {live ? "Stop live logs" : "Start live logs"}
          </Button>
          <RequestError error={logs.error} />
          {live && streamError && <p className="text-muted-foreground">{streamError}</p>}
          {chosenContainer && (
            <pre
              className="bg-muted max-h-80 overflow-auto rounded-md border p-3 text-xs whitespace-pre-wrap"
              aria-label="Container logs"
            >
              {(live ? frame : logs.data?.text) || "Waiting for logs…"}
            </pre>
          )}
        </section>
      )}
    </div>
  );
}
