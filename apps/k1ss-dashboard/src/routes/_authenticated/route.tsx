import { SidebarInset, SidebarProvider, SidebarTrigger } from "@k1ss/components/sidebar";
import { useQuery } from "@tanstack/react-query";
import { createFileRoute, Navigate, Outlet, useMatches } from "@tanstack/react-router";

import { identityQuery } from "../../features/auth/api";
import { SessionStatus } from "../../features/auth/components/session-status";
import { IdentityContext } from "../../features/auth/hooks/identity";
import { DashboardSidebar } from "../../features/dashboard/components/dashboard-sidebar";
import { dashboardRedirect } from "../../features/dashboard/navigation";

export const Route = createFileRoute("/_authenticated")({
  component: DashboardLayout,
});

function DashboardLayout() {
  const identity = useQuery(identityQuery);
  const redirect = useMatches({ select: (matches) => dashboardRedirect(matches.at(-1)?.fullPath) });

  if (identity.data === undefined) {
    return (
      <SessionStatus
        error={identity.error}
        fetching={identity.isFetching}
        retry={() => void identity.refetch()}
      />
    );
  }
  if (!identity.data) {
    return <Navigate to="/login" search={{ redirect }} replace />;
  }

  return (
    <IdentityContext.Provider value={identity.data}>
      <SidebarProvider key={identity.data.session.id}>
        <DashboardSidebar />
        <SidebarInset>
          <header className="p-3">
            <SidebarTrigger />
          </header>
          <Outlet />
        </SidebarInset>
      </SidebarProvider>
    </IdentityContext.Provider>
  );
}
