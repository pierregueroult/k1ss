import { createFileRoute } from "@tanstack/react-router";

import { RepositoriesPage } from "../../features/repositories/components/repositories-page";

export const Route = createFileRoute("/_authenticated/repositories")({
  component: RepositoriesPage,
});
