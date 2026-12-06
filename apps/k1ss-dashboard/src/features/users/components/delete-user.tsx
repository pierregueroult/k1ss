import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@k1ss/components/alert-dialog";
import { Button } from "@k1ss/components/button";
import { useMutation } from "@tanstack/react-query";
import { useState } from "react";

import { RequestError } from "../../auth/components/forms";
import { useCheckSession } from "../../auth/hooks/identity";
import type { User } from "../../auth/schemas";
import { usersApi } from "../api";
import { useRefreshUsers } from "../hooks/queries";

export function DeleteUser({ user }: { user: User }) {
  const [open, setOpen] = useState(false);
  const refreshUsers = useRefreshUsers();
  const checkSession = useCheckSession();
  const mutation = useMutation({
    mutationFn: () => usersApi.delete(user.id),
    onError: checkSession,
    onSuccess: () => {
      setOpen(false);
      void refreshUsers();
    },
  });

  return (
    <AlertDialog
      open={open}
      onOpenChange={(next) => {
        if (mutation.isPending) return;
        mutation.reset();
        setOpen(next);
      }}
    >
      <AlertDialogTrigger
        render={
          <Button type="button" variant="ghost" size="sm" aria-label={`Delete ${user.name}`} />
        }
      >
        Delete
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Delete {user.name}?</AlertDialogTitle>
          <AlertDialogDescription>
            This permanently deletes {user.email} and ends their sessions.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <RequestError error={mutation.error} />
        <AlertDialogFooter>
          <AlertDialogCancel disabled={mutation.isPending}>Cancel</AlertDialogCancel>
          <AlertDialogAction
            type="button"
            variant="destructive"
            disabled={mutation.isPending}
            onClick={() => mutation.mutate()}
          >
            {mutation.isPending ? "Deleting…" : "Delete user"}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
