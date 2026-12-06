import { Badge } from "@k1ss/components/badge";
import { Button } from "@k1ss/components/button";
import { Card, CardContent, CardHeader, CardTitle } from "@k1ss/components/card";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@k1ss/components/table";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";

import { RequestError, TextField } from "../../auth/components/forms";
import { useCheckSession, useIdentity } from "../../auth/hooks/identity";
import { branchesQuery, repositoriesQuery, repositoryApi, tokensQuery } from "../api";
import type { Token } from "../schemas";
import { TokenDialog } from "./token-dialog";

export function RepositoriesPage() {
  const { session, user } = useIdentity();
  const repositories = useQuery(repositoriesQuery(session.id));
  const [selected, setSelected] = useState("");
  const names = repositories.data ?? [];
  const repository = names.includes(selected) ? selected : names[0];
  const canManage = user.role === "owner" || user.role === "admin";

  return (
    <section className="grid min-w-0 gap-6 px-4 pb-8 sm:px-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h1 className="text-2xl font-semibold tracking-tight">Repositories</h1>
        {canManage && <TokenDialog repository={repository} />}
      </div>
      {repositories.isPending && (
        <p role="status" className="text-muted-foreground text-sm">
          Loading repositories…
        </p>
      )}
      <RequestError error={repositories.error} />
      {repositories.isSuccess && names.length === 0 && (
        <p className="text-muted-foreground rounded-xl border p-5 text-sm">
          No repositories yet. The first successful push creates the repository.
        </p>
      )}
      {repository && (
        <div className="grid min-w-0 items-start gap-4 lg:grid-cols-[14rem_minmax(0,1fr)]">
          <ul aria-label="Repositories" className="grid gap-1">
            {names.map((name) => (
              <li key={name}>
                <Button
                  type="button"
                  variant={repository === name ? "secondary" : "ghost"}
                  className="w-full justify-start"
                  onClick={() => setSelected(name)}
                  aria-pressed={repository === name}
                >
                  <span className="truncate">{name}</span>
                </Button>
              </li>
            ))}
          </ul>
          <Branches repository={repository} sessionId={session.id} />
        </div>
      )}
      {canManage && <Tokens sessionId={session.id} />}
    </section>
  );
}

function Branches({ repository, sessionId }: { repository: string; sessionId: string }) {
  const branches = useQuery(branchesQuery(sessionId, repository));
  return (
    <Card className="min-w-0">
      <CardHeader>
        <CardTitle>{repository}</CardTitle>
      </CardHeader>
      <CardContent className="grid gap-4">
        <TextField
          label="Git remote"
          value={`${window.location.origin}/git/${repository}.git`}
          readOnly
        />
        {branches.isPending && (
          <p role="status" className="text-muted-foreground text-sm">
            Loading branches…
          </p>
        )}
        <RequestError error={branches.error} />
        {branches.isSuccess && (
          <Table aria-label="Remote branches">
            <TableHeader>
              <TableRow>
                <TableHead>Branch</TableHead>
                <TableHead>Commit</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {branches.data.length === 0 && (
                <TableRow>
                  <TableCell colSpan={2}>No branches.</TableCell>
                </TableRow>
              )}
              {branches.data.map(({ name, commit }) => (
                <TableRow key={name}>
                  <TableCell>{name}</TableCell>
                  <TableCell className="font-mono text-xs" title={commit}>
                    {commit.slice(0, 12)}
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        )}
      </CardContent>
    </Card>
  );
}

function Tokens({ sessionId }: { sessionId: string }) {
  const tokens = useQuery(tokensQuery(sessionId));
  return (
    <Card>
      <CardHeader>
        <CardTitle>Access tokens</CardTitle>
      </CardHeader>
      <CardContent>
        {tokens.isPending && (
          <p role="status" className="text-muted-foreground text-sm">
            Loading access tokens…
          </p>
        )}
        <RequestError error={tokens.error} />
        {tokens.isSuccess && tokens.data.length === 0 && (
          <p className="text-muted-foreground text-sm">No access tokens.</p>
        )}
        {tokens.data && tokens.data.length > 0 && (
          <ul className="divide-y">
            {tokens.data.map((token) => (
              <TokenRow key={token.id} token={token} sessionId={sessionId} />
            ))}
          </ul>
        )}
      </CardContent>
    </Card>
  );
}

function TokenRow({ token, sessionId }: { token: Token; sessionId: string }) {
  const client = useQueryClient();
  const checkSession = useCheckSession();
  const [confirm, setConfirm] = useState(false);
  const mutation = useMutation({
    mutationFn: () => repositoryApi.revoke(token.id),
    onError: checkSession,
    onSuccess: () =>
      void client.invalidateQueries({ queryKey: tokensQuery(sessionId).queryKey, exact: true }),
  });

  return (
    <li className="grid gap-2 py-2">
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-sm font-medium wrap-anywhere">{token.repository}</span>
        <Badge variant="outline">{token.canPush ? "Read and write" : "Read only"}</Badge>
        <time dateTime={token.createdAt} className="text-muted-foreground text-xs">
          {new Date(token.createdAt).toLocaleString()}
        </time>
        <div className="ml-auto flex gap-1">
          {confirm && (
            <Button
              variant="ghost"
              size="sm"
              disabled={mutation.isPending}
              onClick={() => setConfirm(false)}
            >
              Cancel
            </Button>
          )}
          <Button
            variant={confirm ? "destructive" : "ghost"}
            size="sm"
            disabled={mutation.isPending}
            onClick={() => (confirm ? mutation.mutate() : setConfirm(true))}
          >
            {confirm ? "Confirm revocation" : "Revoke"}
          </Button>
        </div>
      </div>
      <RequestError error={mutation.error} />
    </li>
  );
}
