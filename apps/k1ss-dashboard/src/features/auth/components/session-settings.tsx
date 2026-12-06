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
import { Badge } from "@k1ss/components/badge";
import { Button } from "@k1ss/components/button";
import { Card, CardContent, CardDescription, CardHeader } from "@k1ss/components/card";
import { Spinner } from "@k1ss/components/spinner";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useState } from "react";

import { authApi, isUnauthorized, sessionsQuery } from "../api";
import { useCheckSession, useEndSession, useIdentity } from "../hooks/identity";
import { RequestError } from "./forms";

const dateFormatter = new Intl.DateTimeFormat(undefined, {
  dateStyle: "medium",
  timeStyle: "short",
});

type RevokeAction = { kind: "session"; token: string } | { kind: "others" } | { kind: "all" };

export function SessionSettings() {
  const { session: current } = useIdentity();
  const options = sessionsQuery(current.id);
  const sessions = useQuery(options);
  const client = useQueryClient();
  const checkSession = useCheckSession();
  const endSession = useEndSession();
  const [confirmAll, setConfirmAll] = useState(false);
  const revoke = useMutation({
    mutationFn: (action: RevokeAction) => {
      switch (action.kind) {
        case "session":
          return authApi.revokeSession({ token: action.token });
        case "others":
          return authApi.revokeOtherSessions();
        case "all":
          return authApi.revokeAllSessions();
      }
    },
    onError: checkSession,
    onSuccess: async (_, action) => {
      if (action.kind === "all") {
        await endSession();
        return;
      }
      await client.invalidateQueries({ queryKey: options.queryKey });
    },
  });

  useEffect(() => {
    if (isUnauthorized(sessions.error)) void endSession();
  }, [sessions.error, endSession]);

  return (
    <Card>
      <CardHeader>
        <h2 className="text-base font-semibold">Active sessions</h2>
        <CardDescription>Review where your account is signed in.</CardDescription>
      </CardHeader>
      <CardContent className="grid gap-4">
        <RequestError error={sessions.error ?? revoke.error} />
        {sessions.isPending && (
          <p role="status" className="text-muted-foreground flex items-center gap-2">
            <Spinner /> Loading sessions…
          </p>
        )}
        {sessions.isError && (
          <Button
            type="button"
            variant="outline"
            className="justify-self-start"
            onClick={() => void sessions.refetch()}
            disabled={sessions.isFetching}
          >
            Try again
          </Button>
        )}
        {sessions.data?.length === 0 && (
          <p className="text-muted-foreground">No active sessions.</p>
        )}
        {sessions.data && sessions.data.length > 0 && (
          <>
            <ul className="divide-y border-y">
              {sessions.data.map((session) => {
                const isCurrent = session.id === current.id;
                return (
                  <li
                    key={session.id}
                    className="flex flex-wrap items-center justify-between gap-3 py-3.5"
                  >
                    <div className="min-w-0 flex-1 basis-36">
                      <div className="flex flex-wrap items-center gap-2">
                        <p className="font-medium">{isCurrent ? "This device" : "Other device"}</p>
                        {isCurrent && <Badge variant="secondary">Current</Badge>}
                      </div>
                      <p className="text-muted-foreground mt-1 break-words">
                        {session.userAgent || "Unknown browser"}
                      </p>
                      <p className="text-muted-foreground">
                        Expires{" "}
                        <time dateTime={session.expiresAt}>
                          {dateFormatter.format(new Date(session.expiresAt))}
                        </time>
                      </p>
                    </div>
                    {!isCurrent && (
                      <Button
                        type="button"
                        variant="outline"
                        onClick={() => revoke.mutate({ kind: "session", token: session.token })}
                        disabled={revoke.isPending}
                      >
                        Revoke
                      </Button>
                    )}
                  </li>
                );
              })}
            </ul>
            <div className="flex flex-wrap gap-2">
              {sessions.data.some((session) => session.id !== current.id) && (
                <Button
                  type="button"
                  variant="outline"
                  onClick={() => revoke.mutate({ kind: "others" })}
                  disabled={revoke.isPending}
                >
                  Sign out other sessions
                </Button>
              )}
              <AlertDialog open={confirmAll} onOpenChange={setConfirmAll}>
                <AlertDialogTrigger
                  render={<Button type="button" variant="outline" disabled={revoke.isPending} />}
                >
                  Sign out everywhere
                </AlertDialogTrigger>
                <AlertDialogContent className="mx-auto max-w-[calc(100%-2rem)]">
                  <AlertDialogHeader>
                    <AlertDialogTitle>Sign out everywhere?</AlertDialogTitle>
                    <AlertDialogDescription>
                      This signs you out on all devices, including this one.
                    </AlertDialogDescription>
                  </AlertDialogHeader>
                  <AlertDialogFooter>
                    <AlertDialogCancel>Cancel</AlertDialogCancel>
                    <AlertDialogAction
                      type="button"
                      variant="destructive"
                      onClick={() => {
                        setConfirmAll(false);
                        revoke.mutate({ kind: "all" });
                      }}
                    >
                      Sign out everywhere
                    </AlertDialogAction>
                  </AlertDialogFooter>
                </AlertDialogContent>
              </AlertDialog>
            </div>
          </>
        )}
      </CardContent>
    </Card>
  );
}
