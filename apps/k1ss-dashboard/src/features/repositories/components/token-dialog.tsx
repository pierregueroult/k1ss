import { Button } from "@k1ss/components/button";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@k1ss/components/dialog";
import { Field, FieldGroup, FieldLabel } from "@k1ss/components/field";
import { NativeSelect, NativeSelectOption } from "@k1ss/components/native-select";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useId, useState } from "react";
import type { FormEvent } from "react";

import { RequestError, TextField } from "../../auth/components/forms";
import { useCheckSession, useIdentity } from "../../auth/hooks/identity";
import { formText, useValidation } from "../../auth/hooks/validation";
import { repositoryApi, tokensQuery } from "../api";
import { accessSchema } from "../schemas";

export function TokenDialog({ repository }: { repository?: string }) {
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger render={<Button type="button" size="sm" />}>New access token</DialogTrigger>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>New Git access token</DialogTitle>
          <DialogDescription>
            A read/write token can create its repository on the first successful push.
          </DialogDescription>
        </DialogHeader>
        {open && <TokenForm repository={repository} />}
      </DialogContent>
    </Dialog>
  );
}

function TokenForm({ repository }: { repository?: string }) {
  const { session } = useIdentity();
  const checkSession = useCheckSession();
  const client = useQueryClient();
  const id = useId();
  const [copyStatus, setCopyStatus] = useState("");
  const { errors, validate } = useValidation();
  const mutation = useMutation({
    mutationFn: repositoryApi.issue,
    onError: checkSession,
    onSuccess: () =>
      void client.invalidateQueries({ queryKey: tokensQuery(session.id).queryKey, exact: true }),
    gcTime: 0,
  });

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (mutation.isPending) return;
    const form = new FormData(event.currentTarget);
    const input = validate(accessSchema, {
      repository: formText(form, "repository").trim(),
      canPush: formText(form, "scope") === "write",
    });
    if (input) mutation.mutate(input);
  }

  if (mutation.data) {
    const { token, repository, canPush } = mutation.data;
    const remote = `${window.location.origin}/git/${repository}.git`;
    async function copy() {
      try {
        await navigator.clipboard.writeText(token);
        setCopyStatus("Token copied.");
      } catch {
        setCopyStatus("Copy the token from the field above.");
      }
    }

    return (
      <div className="grid gap-4">
        <pre className="bg-muted overflow-x-auto rounded-lg p-3 text-xs">
          <code>
            {canPush
              ? `git remote add k1ss ${remote}\ngit push -u k1ss HEAD`
              : `git clone ${remote}`}
          </code>
        </pre>
        <p className="text-muted-foreground text-sm">
          Use <code>k1ss</code> as the Git username and this token as the password. Copy it now. It
          is shown once.
        </p>
        <TextField
          name="token"
          label="Access token"
          value={token}
          readOnly
          autoComplete="off"
          spellCheck={false}
        />
        {copyStatus && (
          <p role="status" className="text-muted-foreground text-sm">
            {copyStatus}
          </p>
        )}
        <DialogFooter>
          <DialogClose render={<Button type="button" variant="outline" />}>Done</DialogClose>
          <Button type="button" onClick={() => void copy()}>
            Copy token
          </Button>
        </DialogFooter>
      </div>
    );
  }

  return (
    <form noValidate onSubmit={submit}>
      <FieldGroup className="gap-4">
        <TextField
          label="Repository name"
          name="repository"
          defaultValue={repository}
          error={errors.repository}
          required
        />
        <Field>
          <FieldLabel htmlFor={id}>Access</FieldLabel>
          <NativeSelect id={id} name="scope" defaultValue="write">
            <NativeSelectOption value="write">Read and write</NativeSelectOption>
            <NativeSelectOption value="read">Read only</NativeSelectOption>
          </NativeSelect>
        </Field>
        <RequestError error={mutation.error} />
        <DialogFooter>
          <DialogClose render={<Button type="button" variant="outline" />}>Cancel</DialogClose>
          <Button type="submit" disabled={mutation.isPending}>
            Generate token
          </Button>
        </DialogFooter>
      </FieldGroup>
    </form>
  );
}
