import { createFileRoute } from "@tanstack/react-router";

import { FleetMonitoring } from "../../features/monitoring/components/fleet-monitoring";

export const Route = createFileRoute("/_authenticated/observability")({
  component: FleetMonitoring,
});
