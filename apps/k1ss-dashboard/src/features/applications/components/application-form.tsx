import { Button } from "@k1ss/components/button";
import { Input } from "@k1ss/components/input";
import { useState } from "react";

import { RequestError } from "../../auth/components/forms";
import type { Domain } from "../../domains/schemas";
import { addDatabase, addProposals, changeConnectionVariable, errorTargets } from "../databases";
import { visibleSaveError } from "../save-error";
import {
  POSTGRES_DATA_PATH,
  type Component,
  type Configuration,
  type Environment,
  type Network,
  type Revision,
  type Secret,
  type Volume,
} from "../schemas";
import { DockerfilePicker } from "./dockerfile-picker";
import { EnvironmentFields } from "./environment-fields";
import { NetworkingFields } from "./networking-fields";
import { PostgresFields } from "./postgres-fields";
import { VolumeFields } from "./volume-fields";

type Props = {
  revision?: Revision;
  clusters: { id: string; name: string }[];
  busy: boolean;
  secrets: Secret[];
  domains: Domain[];
  /** The last save error, shown under the database or connection it is about. */
  error: Error | null;
  onSave: (draft: Configuration) => void;
  onCancel: () => void;
};

const emptyConfiguration: Configuration = {
  name: "",
  description: "",
  components: [],
  environments: [],
  network: { endpoints: [], connections: [] },
  volumes: [],
};

export function ApplicationForm({
  revision,
  clusters,
  busy,
  secrets,
  domains,
  error,
  onSave,
  onCancel,
}: Props) {
  const [draft, setDraftState] = useState(revision?.configuration ?? emptyConfiguration);
  // The save error the user has edited the draft since.
  const [editedSince, setEditedSince] = useState<Error | null>(null);
  const message = visibleSaveError(error, draft, error !== null && editedSince === error);
  const targets = message ? errorTargets(message, draft, revision?.configuration) : null;
  const connectionErrors = new Map(targets?.connections.map((id) => [id, message ?? ""]) ?? []);
  const databaseFull =
    draft.components.length >= 100 ||
    draft.network.endpoints.length >= 30 ||
    draft.volumes.length >= 20;

  function setDraft(next: Configuration) {
    setDraftState(next);
    setEditedSince(error);
  }

  function changeComponent(component: Component) {
    setDraft({
      ...draft,
      components: draft.components.map((item) => (item.id === component.id ? component : item)),
    });
  }

  function removeComponent(id: string) {
    const endpoints = draft.network.endpoints.filter((endpoint) => endpoint.componentId !== id);
    const endpointIds = new Set(endpoints.map((endpoint) => endpoint.id));
    setDraft({
      ...draft,
      components: draft.components.filter((component) => component.id !== id),
      volumes: draft.volumes.map((volume) =>
        volume.mount?.componentId === id ? { ...volume, mount: null } : volume,
      ),
      network: {
        endpoints,
        connections: draft.network.connections.filter(
          (connection) => connection.sourceId !== id && endpointIds.has(connection.endpointId),
        ),
      },
      environments: draft.environments.map((environment) => ({
        ...environment,
        variables: environment.variables.filter((variable) => variable.componentId !== id),
        secretBindings: environment.secretBindings.filter((binding) => binding.componentId !== id),
        routes: environment.routes.filter((route) => endpointIds.has(route.endpointId)),
        overrides: Object.fromEntries(
          Object.entries(environment.overrides).filter(([componentId]) => componentId !== id),
        ),
      })),
    });
  }

  function changeVolume(volume: Volume) {
    setDraft({
      ...draft,
      volumes: draft.volumes.map((item) => (item.id === volume.id ? volume : item)),
    });
  }

  /** Drops the Git source of a component; its build-time inputs move to run time. */
  function dropGitSource(component: Component) {
    const runtimeOnly = <Input extends { componentId: string; build: boolean }>(input: Input) =>
      input.componentId === component.id && input.build
        ? { ...input, build: false, runtime: true }
        : input;
    setDraft({
      ...draft,
      components: draft.components.map((item) =>
        item.id === component.id ? { ...component, git: undefined } : item,
      ),
      network: {
        ...draft.network,
        connections: draft.network.connections.map((connection) =>
          connection.sourceId === component.id && connection.variables?.some(({ build }) => build)
            ? connection.variables.reduce(
                (current, { key, build }) =>
                  build ? changeConnectionVariable(current, key, { build: false }) : current,
                connection,
              )
            : connection,
        ),
      },
      environments: draft.environments.map((environment) => ({
        ...environment,
        variables: environment.variables.map(runtimeOnly),
        secretBindings: environment.secretBindings
          .map(runtimeOnly)
          .map((binding) =>
            binding.build ? binding : { ...binding, buildMode: "secret" as const },
          ),
      })),
    });
  }

  /** A removed endpoint takes its public routes with it. */
  function changeNetwork(network: Network) {
    const endpointIds = new Set(network.endpoints.map(({ id }) => id));
    setDraft({
      ...draft,
      network,
      environments: draft.environments.map((environment) => ({
        ...environment,
        routes: environment.routes.filter((route) => endpointIds.has(route.endpointId)),
      })),
    });
  }

  function changeEnvironment(environment: Environment) {
    setDraft({
      ...draft,
      environments: draft.environments.map((item) =>
        item.id === environment.id ? environment : item,
      ),
    });
  }

  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        onSave(draft);
      }}
    >
      <fieldset disabled={busy} className="space-y-5">
        {message && !targets && <RequestError error={new Error(message)} />}
        <div className="grid gap-3 md:grid-cols-2">
          <label className="space-y-1 text-sm">
            Name
            <Input
              required
              maxLength={128}
              value={draft.name}
              onChange={(e) => setDraft({ ...draft, name: e.target.value })}
            />
          </label>
          <label className="space-y-1 text-sm">
            Description
            <Input
              maxLength={2000}
              value={draft.description}
              onChange={(e) => setDraft({ ...draft, description: e.target.value })}
            />
          </label>
        </div>
        <section className="space-y-3">
          <div className="flex items-center justify-between gap-3">
            <h2 className="font-medium">Components</h2>
            <div className="flex flex-wrap justify-end gap-2">
              <Button
                type="button"
                variant="outline"
                disabled={databaseFull}
                onClick={() => setDraft(addDatabase(draft))}
              >
                Add PostgreSQL database
              </Button>
              <Button
                type="button"
                variant="outline"
                disabled={draft.components.length >= 100}
                onClick={() =>
                  setDraft({
                    ...draft,
                    components: [
                      ...draft.components,
                      {
                        id: crypto.randomUUID(),
                        name: "",
                        kind: "service",
                        image: null,
                        replicas: 1,
                      },
                    ],
                  })
                }
              >
                Add component
              </Button>
            </div>
          </div>
          <DockerfilePicker
            room={100 - draft.components.length}
            onAdd={(repository, branch, proposals) =>
              setDraft(addProposals(draft, repository, branch, proposals))
            }
          />
          {draft.components.map((component) => {
            const postgres = component.postgres;
            if (postgres)
              return (
                <div
                  key={component.id}
                  className="grid grid-cols-1 items-end gap-3 rounded-lg border p-4 md:grid-cols-5"
                >
                  <label className="flex flex-col gap-1 text-sm md:col-span-2">
                    Name
                    <Input
                      required
                      value={component.name}
                      onChange={(e) => changeComponent({ ...component, name: e.target.value })}
                    />
                  </label>
                  <Button
                    type="button"
                    variant="outline"
                    className="md:col-start-5"
                    onClick={() => removeComponent(component.id)}
                  >
                    Remove
                  </Button>
                  <PostgresFields
                    component={{ ...component, postgres }}
                    saved={Boolean(
                      revision?.configuration.components.some(
                        (saved) => saved.id === component.id && saved.postgres,
                      ),
                    )}
                    volume={draft.volumes.find(
                      ({ mount }) =>
                        mount?.componentId === component.id && mount.path === POSTGRES_DATA_PATH,
                    )}
                    secretName={secrets.find(({ id }) => id === postgres.passwordSecretId)?.name}
                    error={targets?.components.includes(component.id) ? message : null}
                    onChange={changeComponent}
                    onVolumeChange={changeVolume}
                  />
                </div>
              );
            return (
              <div
                key={component.id}
                className="grid items-end gap-3 rounded-lg border p-4 md:grid-cols-5"
              >
                <label className="space-y-1 text-sm">
                  Name
                  <Input
                    required
                    value={component.name}
                    onChange={(e) => changeComponent({ ...component, name: e.target.value })}
                  />
                </label>
                <label className="space-y-1 text-sm">
                  Type
                  <select
                    className="bg-background block h-9 w-full rounded-md border px-2"
                    value={component.kind}
                    onChange={(e) =>
                      changeComponent({
                        ...component,
                        kind: e.target.value === "stateful" ? "stateful" : "service",
                      })
                    }
                  >
                    <option value="service">Service</option>
                    <option value="stateful">Stateful</option>
                  </select>
                </label>
                <label className="space-y-1 text-sm">
                  OCI image
                  <Input
                    value={component.image ?? ""}
                    onChange={(e) =>
                      changeComponent({ ...component, image: e.target.value || null })
                    }
                  />
                </label>
                <label className="space-y-1 text-sm">
                  Replicas
                  <Input
                    required
                    type="number"
                    min={0}
                    max={65535}
                    value={Number.isNaN(component.replicas) ? "" : String(component.replicas)}
                    onChange={(e) =>
                      changeComponent({ ...component, replicas: e.target.valueAsNumber })
                    }
                  />
                </label>
                <Button
                  type="button"
                  variant="outline"
                  onClick={() => removeComponent(component.id)}
                >
                  Remove
                </Button>
                <details className="md:col-span-5">
                  <summary className="cursor-pointer text-sm">Git source</summary>
                  {component.git ? (
                    <div className="mt-2 grid gap-2 md:grid-cols-5">
                      {(["repository", "branch", "context", "dockerfile"] as const).map((field) => (
                        <label key={field} className="space-y-1 text-sm">
                          {field}
                          <Input
                            required
                            value={component.git?.[field] ?? ""}
                            onChange={(event) => {
                              if (component.git)
                                changeComponent({
                                  ...component,
                                  git: { ...component.git, [field]: event.target.value },
                                });
                            }}
                          />
                        </label>
                      ))}
                      <Button
                        type="button"
                        variant="outline"
                        onClick={() => dropGitSource(component)}
                      >
                        Use OCI
                      </Button>
                    </div>
                  ) : (
                    <Button
                      type="button"
                      variant="outline"
                      className="mt-2"
                      onClick={() =>
                        changeComponent({
                          ...component,
                          git: {
                            repository: "",
                            branch: "main",
                            context: ".",
                            dockerfile: "Dockerfile",
                          },
                        })
                      }
                    >
                      Use Git
                    </Button>
                  )}
                </details>
                <details className="md:col-span-5">
                  <summary className="cursor-pointer text-sm">Resources and readiness</summary>
                  <div className="mt-2 grid gap-3 md:grid-cols-4">
                    <label className="space-y-1 text-sm">
                      CPU (millicores)
                      <Input
                        type="number"
                        min={1}
                        value={String(component.cpuMillis ?? "")}
                        onChange={(e) =>
                          changeComponent({
                            ...component,
                            cpuMillis: e.target.valueAsNumber || undefined,
                          })
                        }
                      />
                    </label>
                    <label className="space-y-1 text-sm">
                      Memory (MiB)
                      <Input
                        type="number"
                        min={1}
                        value={String(component.memoryMib ?? "")}
                        onChange={(e) =>
                          changeComponent({
                            ...component,
                            memoryMib: e.target.valueAsNumber || undefined,
                          })
                        }
                      />
                    </label>
                    <label className="space-y-1 text-sm">
                      Readiness path
                      <Input
                        placeholder="/health"
                        value={component.readiness?.path ?? ""}
                        onChange={(e) =>
                          changeComponent({
                            ...component,
                            readiness: e.target.value
                              ? { path: e.target.value, port: component.readiness?.port ?? 8080 }
                              : undefined,
                          })
                        }
                      />
                    </label>
                    <label className="space-y-1 text-sm">
                      Readiness port
                      <Input
                        type="number"
                        min={1}
                        max={65535}
                        value={String(component.readiness?.port ?? "")}
                        disabled={!component.readiness}
                        onChange={(e) =>
                          changeComponent({
                            ...component,
                            readiness: component.readiness && {
                              ...component.readiness,
                              port: e.target.valueAsNumber,
                            },
                          })
                        }
                      />
                    </label>
                  </div>
                </details>
              </div>
            );
          })}
        </section>
        <VolumeFields
          components={draft.components}
          volumes={draft.volumes}
          onChange={(volumes) => setDraft({ ...draft, volumes })}
        />
        <NetworkingFields
          components={draft.components}
          network={draft.network}
          connectionErrors={connectionErrors}
          onChange={changeNetwork}
        />
        <section className="space-y-3">
          <div className="flex items-center justify-between gap-3">
            <h2 className="font-medium">Environments</h2>
            <Button
              type="button"
              variant="outline"
              disabled={draft.environments.length >= 30}
              onClick={() =>
                setDraft({
                  ...draft,
                  environments: [
                    ...draft.environments,
                    {
                      id: crypto.randomUUID(),
                      name: "",
                      clusterId: "",
                      namespace: "",
                      overrides: {},
                      variables: [],
                      secretBindings: [],
                      routes: [],
                    },
                  ],
                })
              }
            >
              Add environment
            </Button>
          </div>
          {draft.environments.map((environment) => (
            <EnvironmentFields
              key={environment.id}
              environment={environment}
              components={draft.components}
              clusters={clusters}
              secrets={secrets}
              endpoints={draft.network.endpoints}
              domains={domains}
              existing={
                revision?.configuration.environments.some(({ id }) => id === environment.id) ??
                false
              }
              onChange={changeEnvironment}
              onRemove={() =>
                setDraft({
                  ...draft,
                  environments: draft.environments.filter(({ id }) => id !== environment.id),
                })
              }
            />
          ))}
        </section>
        <div className="flex gap-2">
          <Button type="submit">{busy ? "Saving…" : "Save configuration"}</Button>
          <Button type="button" variant="outline" onClick={onCancel}>
            Cancel
          </Button>
        </div>
      </fieldset>
    </form>
  );
}
