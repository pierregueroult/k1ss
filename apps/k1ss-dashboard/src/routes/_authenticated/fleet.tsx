import { createFileRoute } from "@tanstack/react-router";

import { FleetOverview } from "../../features/fleet/components/fleet-overview";

export const Route = createFileRoute("/_authenticated/fleet")({
  component: FleetOverview,
});
