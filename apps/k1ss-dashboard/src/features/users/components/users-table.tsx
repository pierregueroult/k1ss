import { Badge } from "@k1ss/components/badge";
import { Button } from "@k1ss/components/button";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@k1ss/components/table";
import { useQuery } from "@tanstack/react-query";

import { RequestError } from "../../auth/components/forms";
import { useIdentity } from "../../auth/hooks/identity";
import { roleLabels } from "../../auth/schemas";
import { usersQuery } from "../api";
import { DeleteUser } from "./delete-user";
import { EditUser } from "./edit-user";

export function UsersTable() {
  const { session, user: actor } = useIdentity();
  const users = useQuery(usersQuery(session.id));

  if (users.isPending)
    return (
      <p role="status" className="text-muted-foreground text-sm">
        Loading users…
      </p>
    );
  if (users.isError) {
    return (
      <div className="grid justify-items-start gap-3">
        <RequestError error={users.error} />
        <Button type="button" variant="outline" onClick={() => void users.refetch()}>
          Try again
        </Button>
      </div>
    );
  }

  return (
    <div className="min-w-0 rounded-xl border">
      <Table aria-label="Users">
        <TableHeader>
          <TableRow>
            <TableHead>Name</TableHead>
            <TableHead>Email</TableHead>
            <TableHead>Role</TableHead>
            <TableHead className="text-end">Actions</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {users.data.map((user) => {
            const isSelf = user.id === actor.id;
            const isOwner = user.role === "owner";

            return (
              <TableRow key={user.id}>
                <TableCell className="font-medium">{user.name}</TableCell>
                <TableCell>{user.email}</TableCell>
                <TableCell>
                  <Badge variant="outline">{roleLabels[user.role]}</Badge>
                </TableCell>
                <TableCell>
                  <div className="flex justify-end gap-1">
                    {(!isOwner || isSelf) && <EditUser user={user} lockRole={isSelf || isOwner} />}
                    {!isOwner && !isSelf && <DeleteUser user={user} />}
                  </div>
                </TableCell>
              </TableRow>
            );
          })}
        </TableBody>
      </Table>
    </div>
  );
}
