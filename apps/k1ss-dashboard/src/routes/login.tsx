import { useQuery } from "@tanstack/react-query";
import { createFileRoute, Navigate } from "@tanstack/react-router";

import { identityQuery } from "../features/auth/api";
import { Login } from "../features/auth/components/login";
import { SessionStatus } from "../features/auth/components/session-status";
import { dashboardRedirect } from "../features/dashboard/navigation";

export const Route = createFileRoute("/login")({
  validateSearch: (search) => ({
    redirect: dashboardRedirect(typeof search.redirect === "string" ? search.redirect : undefined),
  }),
  component: LoginPage,
});

function LoginPage() {
  const identity = useQuery(identityQuery);
  const { redirect } = Route.useSearch();

  if (identity.data === undefined) {
    return (
      <SessionStatus
        error={identity.error}
        fetching={identity.isFetching}
        retry={() => void identity.refetch()}
      />
    );
  }
  if (identity.data) return <Navigate to={redirect ?? "/"} replace />;
  return <Login />;
}
