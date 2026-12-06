import { createFileRoute } from "@tanstack/react-router";

import { ApplicationsPage } from "../../features/applications/components/applications-page";

export const Route = createFileRoute("/_authenticated/applications")({
  component: ApplicationsPage,
});
