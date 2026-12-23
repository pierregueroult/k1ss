import { Button } from "@k1ss/components/button";
import { Field, FieldError, FieldLabel } from "@k1ss/components/field";
import { NativeSelect, NativeSelectOption } from "@k1ss/components/native-select";
import { useQuery } from "@tanstack/react-query";
import { useId, useReducer } from "react";

import { errorMessage } from "../../auth/api";
import { useIdentity } from "../../auth/hooks/identity";
import { branchesQuery, dockerfilesQuery, repositoriesQuery } from "../../repositories/api";
import type { Proposal } from "../../repositories/schemas";
import { initialPicker, pickerReducer, validRow, type Row } from "./dockerfile-picker-state";
import { ProposalRows } from "./proposal-rows";

type Props = {
  /** How many more components the application may hold. */
  room: number;
  onAdd: (repository: string, branch: string, proposals: Proposal[]) => void;
};

/** Proposes components from the Dockerfiles of a repository branch. */
export function DockerfilePicker({ room, onAdd }: Props) {
  const id = useId();
  const { session } = useIdentity();
  const [state, dispatch] = useReducer(pickerReducer, initialPicker);
  const { repository, branch, target, rows } = state;
  const repositories = useQuery({ ...repositoriesQuery(session.id), refetchInterval: false });
  const branches = useQuery({
    ...branchesQuery(session.id, repository),
    enabled: Boolean(repository),
    refetchInterval: false,
  });
  const detection = useQuery(
    dockerfilesQuery(session.id, target?.repository ?? "", target?.branch ?? ""),
  );
  const detected = target && detection.data && !detection.isFetching ? detection.data : null;
  const current: Row[] | null =
    rows ??
    detected?.map((proposal) => ({ ...proposal, selected: true, origin: proposal.dockerfile })) ??
    null;
  const chosen = current?.filter(({ selected }) => selected) ?? [];
  const valid = chosen.length > 0 && chosen.length <= room && chosen.every(validRow);
  const detectionError = target && detection.error ? errorMessage(detection.error) : null;

  function detect() {
    const same = target?.repository === repository && target.branch === branch;
    dispatch({ type: "detect" });
    if (same) void detection.refetch();
  }

  function change(index: number, row: Partial<Row>) {
    if (current)
      dispatch({
        type: "rows",
        rows: current.map((item, position) => (position === index ? { ...item, ...row } : item)),
      });
  }

  return (
    <section className="flex flex-col gap-3 rounded-lg border p-4">
      <h3 className="text-sm font-medium">Start from a repository</h3>
      <div className="flex flex-col gap-3 md:flex-row md:items-end">
        <Field className="md:w-64">
          <FieldLabel htmlFor={`${id}-repository`}>Repository</FieldLabel>
          <NativeSelect
            id={`${id}-repository`}
            className="w-full"
            value={repository}
            onChange={(event) => dispatch({ type: "repository", value: event.target.value })}
          >
            <NativeSelectOption value="">Select a repository</NativeSelectOption>
            {repositories.data?.map((name) => (
              <NativeSelectOption key={name} value={name}>
                {name}
              </NativeSelectOption>
            ))}
          </NativeSelect>
          {repositories.error && <FieldError>{errorMessage(repositories.error)}</FieldError>}
        </Field>
        <Field className="md:w-64" data-invalid={Boolean(detectionError)}>
          <FieldLabel htmlFor={`${id}-branch`}>Branch</FieldLabel>
          <NativeSelect
            id={`${id}-branch`}
            className="w-full"
            value={branch}
            disabled={!repository}
            aria-invalid={Boolean(detectionError)}
            aria-describedby={detectionError ? `${id}-detection-error` : undefined}
            onChange={(event) => dispatch({ type: "branch", value: event.target.value })}
          >
            <NativeSelectOption value="">Select a branch</NativeSelectOption>
            {branches.data?.map(({ name }) => (
              <NativeSelectOption key={name} value={name}>
                {name}
              </NativeSelectOption>
            ))}
          </NativeSelect>
          {branches.error && <FieldError>{errorMessage(branches.error)}</FieldError>}
          {detectionError && <FieldError id={`${id}-detection-error`}>{detectionError}</FieldError>}
        </Field>
        <Button
          type="button"
          variant="outline"
          disabled={!repository || !branch || detection.isFetching}
          onClick={detect}
        >
          {detection.isFetching ? "Detecting…" : "Detect Dockerfiles"}
        </Button>
      </div>
      {current?.length === 0 && (
        <p className="text-muted-foreground text-sm">No Dockerfile found on this branch.</p>
      )}
      {current && current.length > 0 && target && (
        <div className="flex flex-col gap-3">
          <ProposalRows id={id} rows={current} onChange={change} />
          {chosen.length > room && (
            <p className="text-destructive text-sm">
              The application can hold {room} more components.
            </p>
          )}
          <Button
            type="button"
            className="w-full sm:w-fit"
            disabled={!valid}
            onClick={() => {
              onAdd(
                target.repository,
                target.branch,
                chosen.map(({ selected: _selected, origin: _origin, ...proposal }) => ({
                  ...proposal,
                  name: proposal.name.trim(),
                  context: proposal.context.trim(),
                  dockerfile: proposal.dockerfile.trim(),
                })),
              );
              dispatch({ type: "added" });
            }}
          >
            Add components
          </Button>
        </div>
      )}
    </section>
  );
}
