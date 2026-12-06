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
import { useState } from "react";

import { RequestError } from "../../auth/components/forms";
import { useFleetMutation } from "../hooks/mutation";

export function ConfirmAction({
  label,
  subject,
  description,
  action,
}: {
  label: string;
  subject: string;
  description: string;
  action: () => Promise<unknown>;
}) {
  const [open, setOpen] = useState(false);
  const mutation = useFleetMutation(action, () => setOpen(false));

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
          <Button type="button" variant="ghost" size="sm" aria-label={`${label} ${subject}`} />
        }
      >
        {label}
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>
            {label} {subject}?
          </AlertDialogTitle>
          <AlertDialogDescription>{description}</AlertDialogDescription>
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
            {mutation.isPending ? "Applying…" : label}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
