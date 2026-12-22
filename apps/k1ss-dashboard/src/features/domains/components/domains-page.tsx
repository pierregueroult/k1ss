import {
  AlertDialog,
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
import { Card, CardContent, CardHeader, CardTitle } from "@k1ss/components/card";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";

import { isRoutesQuery } from "../../applications/api";
import { RequestError } from "../../auth/components/forms";
import { useCheckSession, useIdentity } from "../../auth/hooks/identity";
import { clustersQuery } from "../../clusters/api";
import { domainsApi, domainsQuery } from "../api";
import { domainStatusLabels, type Domain, type DomainStatus } from "../schemas";
import { AddDomainDialog } from "./add-domain-dialog";
import { DomainRecords } from "./domain-records";

const statusVariants: Record<DomainStatus, "secondary" | "outline" | "destructive"> = {
  verified: "secondary",
  pending: "outline",
  error: "destructive",
};

const messageClasses: Record<DomainStatus, string> = {
  verified: "text-muted-foreground text-sm wrap-anywhere",
  pending: "text-muted-foreground text-sm wrap-anywhere",
  error: "text-destructive text-sm wrap-anywhere",
};

export function DomainsPage() {
  const { session, user } = useIdentity();
  const canManage = user.role === "owner" || user.role === "admin";
  const domains = useQuery(domainsQuery(session.id));
  const clusters = useQuery({ ...clustersQuery(session.id), refetchInterval: false });
  const clusterList = clusters.data?.clusters ?? [];

  return (
    <section className="grid min-w-0 gap-6 px-4 pb-8 sm:px-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex flex-col gap-1">
          <h1 className="text-2xl font-semibold tracking-tight">Domains</h1>
          <p className="text-muted-foreground text-sm">
            Point a domain at the public entries of a cluster, then route its subdomains to
            applications.
          </p>
        </div>
        {canManage && clusterList.length > 0 && <AddDomainDialog clusters={clusterList} />}
      </div>
      {domains.isPending && (
        <p role="status" className="text-muted-foreground text-sm">
          Loading domains…
        </p>
      )}
      <RequestError error={domains.error ?? clusters.error} />
      {domains.isSuccess && domains.data.length === 0 && (
        <p className="text-muted-foreground rounded-xl border p-5 text-sm">
          No domains yet.
          {canManage &&
            clusters.isSuccess &&
            clusterList.length === 0 &&
            " Create a cluster first."}
        </p>
      )}
      {domains.data?.map((domain) => (
        <DomainCard
          key={domain.id}
          domain={domain}
          cluster={clusterList.find(({ id }) => id === domain.clusterId)?.name}
          canManage={canManage}
        />
      ))}
    </section>
  );
}

function DomainCard({
  domain,
  cluster,
  canManage,
}: {
  domain: Domain;
  cluster?: string;
  canManage: boolean;
}) {
  const { session } = useIdentity();
  const checkSession = useCheckSession();
  const client = useQueryClient();
  const refresh = () => client.invalidateQueries({ queryKey: domainsQuery(session.id).queryKey });
  const check = useMutation({
    mutationFn: () => domainsApi.check(domain.id),
    onError: checkSession,
    // A check can activate or withdraw the routes of the domain's applications.
    onSuccess: () =>
      Promise.all([
        refresh(),
        client.invalidateQueries({
          predicate: ({ queryKey }) => isRoutesQuery(session.id, queryKey),
        }),
      ]),
  });

  return (
    <Card className="min-w-0">
      <CardHeader>
        <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
          <div className="flex min-w-0 flex-col gap-1">
            <div className="flex flex-wrap items-center gap-2">
              <CardTitle className="wrap-anywhere">{domain.name}</CardTitle>
              <Badge variant={statusVariants[domain.status]}>
                {domainStatusLabels[domain.status]}
              </Badge>
            </div>
            <p className="text-muted-foreground text-sm">
              Cluster {cluster ?? domain.clusterId} ·{" "}
              {domain.checkedAt ? (
                <>
                  Checked <time dateTime={domain.checkedAt}>{formatDate(domain.checkedAt)}</time>
                </>
              ) : (
                "Not checked yet"
              )}
            </p>
          </div>
          {canManage && (
            <div className="flex flex-wrap gap-2">
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={check.isPending}
                onClick={() => check.mutate()}
              >
                {check.isPending ? "Checking…" : "Check now"}
              </Button>
              <DeleteDomain domain={domain} onDeleted={refresh} />
            </div>
          )}
        </div>
      </CardHeader>
      <CardContent className="flex min-w-0 flex-col gap-4">
        {domain.message && <p className={messageClasses[domain.status]}>{domain.message}</p>}
        <RequestError error={check.error} />
        <DomainRecords domain={domain.name} records={domain.instructions} />
      </CardContent>
    </Card>
  );
}

function DeleteDomain({ domain, onDeleted }: { domain: Domain; onDeleted: () => Promise<void> }) {
  const [open, setOpen] = useState(false);
  const checkSession = useCheckSession();
  const mutation = useMutation({
    mutationFn: () => domainsApi.remove(domain.id),
    onError: checkSession,
    onSuccess: async () => {
      await onDeleted();
      setOpen(false);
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
      <AlertDialogTrigger render={<Button type="button" variant="destructive" size="sm" />}>
        Delete
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Delete {domain.name}?</AlertDialogTitle>
          <AlertDialogDescription>
            Applications can no longer use its subdomains. A domain used by a route stays until the
            route is removed.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <RequestError error={mutation.error} />
        <AlertDialogFooter>
          <AlertDialogCancel disabled={mutation.isPending}>Cancel</AlertDialogCancel>
          <Button
            type="button"
            variant="destructive"
            disabled={mutation.isPending}
            onClick={() => mutation.mutate()}
          >
            {mutation.isPending ? "Deleting…" : "Delete domain"}
          </Button>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

function formatDate(value: string) {
  return new Date(value).toLocaleString();
}
