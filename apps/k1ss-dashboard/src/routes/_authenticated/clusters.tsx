import { createFileRoute } from "@tanstack/react-router";

import { ClustersPage } from "../../features/clusters/components/clusters-page";

export const Route = createFileRoute("/_authenticated/clusters")({
  component: ClustersPage,
});
