import { Badge } from "@k1ss/components/badge";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@k1ss/components/table";
import { useQuery } from "@tanstack/react-query";
import { useId, type ReactNode } from "react";

import { RequestError } from "../../auth/components/forms";
import { domainStatusLabels } from "../../domains/schemas";
import { routesQuery } from "../api";
import type { Configuration, RouteState } from "../schemas";

type Variant = "secondary" | "outline" | "destructive";

const dnsVariants: Record<RouteState["dnsStatus"], Variant> = {
  verified: "secondary",
  pending: "outline",
  error: "destructive",
};

const certificateLabels: Record<NonNullable<RouteState["certificate"]>, [string, Variant]> = {
  issued: ["Certificate issued", "secondary"],
  pending: ["Certificate pending", "outline"],
  failed: ["Certificate failed", "destructive"],
};

/** The public routes of an application and their DNS, certificate and HTTPS state. */
export function RouteStatus({
  sessionId,
  applicationId,
  configuration,
}: {
  sessionId: string;
  applicationId: string;
  configuration: Configuration;
}) {
  const hasRoutes = configuration.environments.some(({ routes }) => routes.length > 0);
  const routes = useQuery(routesQuery(sessionId, hasRoutes ? applicationId : ""));
  if (!hasRoutes) return null;

  return (
    <section className="flex min-w-0 flex-col gap-2">
      <h2 className="font-medium">Public routes</h2>
      <RequestError error={routes.error} />
      {routes.isPending && (
        <p role="status" className="text-muted-foreground">
          Loading public routes…
        </p>
      )}
      {routes.data
        ?.filter((environment) => environment.routes.length > 0)
        .map((environment) => (
          <EnvironmentRoutes
            key={environment.environmentId}
            name={
              configuration.environments.find(({ id }) => id === environment.environmentId)?.name ??
              environment.environmentId
            }
          >
            <TableHeader>
              <TableRow>
                <TableHead>Address</TableHead>
                <TableHead>Endpoint</TableHead>
                <TableHead>State</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {environment.routes.map((route) => (
                <TableRow key={route.id}>
                  <TableCell className="align-top">
                    <span className="font-mono text-xs wrap-anywhere">
                      https://{route.hostname}
                      {route.path === "/" ? "" : route.path}
                    </span>
                  </TableCell>
                  <TableCell className="align-top">
                    {configuration.network.endpoints.find(({ id }) => id === route.endpointId)
                      ?.name ?? route.endpointId}
                  </TableCell>
                  <TableCell className="whitespace-normal">
                    <RouteBadges route={route} />
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </EnvironmentRoutes>
        ))}
    </section>
  );
}

/** The routes table of one environment, named after it. */
function EnvironmentRoutes({ name, children }: { name: string; children: ReactNode }) {
  const id = useId();
  return (
    <div className="flex min-w-0 flex-col gap-1">
      <h3 id={id} className="text-muted-foreground">
        {name}
      </h3>
      <Table aria-labelledby={id}>{children}</Table>
    </div>
  );
}

function RouteBadges({ route }: { route: RouteState }) {
  const certificate = route.certificate && certificateLabels[route.certificate];
  const messages = [
    route.message,
    route.certificate === "issued" ? null : route.certificateMessage,
    route.reachable === false ? route.reachableMessage : null,
  ].filter((message): message is string => Boolean(message));

  return (
    <div className="flex min-w-0 flex-col gap-1">
      <div className="flex flex-wrap gap-1">
        <Badge variant={route.status === "active" ? "secondary" : "outline"}>
          {route.status === "active" ? "Active" : "Waiting for DNS"}
        </Badge>
        <Badge variant={dnsVariants[route.dnsStatus]}>
          DNS {domainStatusLabels[route.dnsStatus].toLowerCase()}
        </Badge>
        {certificate && <Badge variant={certificate[1]}>{certificate[0]}</Badge>}
        {route.reachable !== null && (
          <Badge variant={route.reachable ? "secondary" : "destructive"}>
            {route.reachable ? "Reachable" : "Unreachable"}
          </Badge>
        )}
      </div>
      {messages.map((message) => (
        <p key={message} className="text-muted-foreground text-xs wrap-anywhere">
          {message}
        </p>
      ))}
      {route.checkedAt && (
        <p className="text-muted-foreground text-xs">
          DNS checked{" "}
          <time dateTime={route.checkedAt}>{new Date(route.checkedAt).toLocaleString()}</time>
        </p>
      )}
    </div>
  );
}
