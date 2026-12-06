import { createFileRoute, Navigate } from "@tanstack/react-router";

import { useIdentity } from "../../features/auth/hooks/identity";
import { canManageUsers } from "../../features/auth/schemas";
import { CreateUser } from "../../features/users/components/create-user";
import { UsersTable } from "../../features/users/components/users-table";

export const Route = createFileRoute("/_authenticated/users")({
  component: UsersPage,
});

function UsersPage() {
  const { user } = useIdentity();

  if (!canManageUsers(user.role)) return <Navigate to="/fleet" replace />;

  return (
    <section className="grid gap-6 px-4 pb-8 sm:px-6">
      <h1 className="text-2xl font-semibold tracking-tight">Users</h1>
      <div className="grid min-w-0 items-start gap-6 xl:grid-cols-[minmax(0,1fr)_20rem]">
        <UsersTable />
        <CreateUser />
      </div>
    </section>
  );
}
