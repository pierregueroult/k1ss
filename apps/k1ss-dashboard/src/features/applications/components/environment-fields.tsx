import { Alert, AlertDescription } from "@k1ss/components/alert";
import { Button } from "@k1ss/components/button";
import { Field, FieldLabel } from "@k1ss/components/field";
import { Input } from "@k1ss/components/input";
import { NativeSelect, NativeSelectOption } from "@k1ss/components/native-select";
import { Switch } from "@k1ss/components/switch";
import { useId } from "react";

import type { Domain } from "../../domains/schemas";
import type { Binding, Component, Environment, Network, Secret, Variable } from "../schemas";
import { RouteFields } from "./route-fields";

type Props = {
  environment: Environment;
  components: Component[];
  clusters: { id: string; name: string }[];
  existing: boolean;
  secrets: Secret[];
  endpoints: Network["endpoints"];
  domains: Domain[];
  onChange: (environment: Environment) => void;
  onRemove: () => void;
};

export function EnvironmentFields({
  environment,
  components,
  clusters,
  existing,
  secrets,
  endpoints,
  domains,
  onChange,
  onRemove,
}: Props) {
  function override(
    componentId: string,
    values: { image?: string | null; replicas?: number | null },
  ) {
    const current = environment.overrides[componentId] ?? { image: null, replicas: null };
    onChange({
      ...environment,
      overrides: { ...environment.overrides, [componentId]: { ...current, ...values } },
    });
  }

  const available = secrets.filter(
    (secret) => !secret.environmentId || secret.environmentId === environment.id,
  );

  const sources = new Set(components.filter(({ git }) => git).map(({ id }) => id));

  function changeBinding(index: number, binding: Binding) {
    onChange({
      ...environment,
      secretBindings: environment.secretBindings.map((item, position) =>
        position === index ? binding : item,
      ),
    });
  }

  function changeVariable(index: number, variable: Variable) {
    onChange({
      ...environment,
      variables: environment.variables.map((item, position) =>
        position === index ? variable : item,
      ),
    });
  }

  /** A component without a Git source builds nothing: its inputs stay run time only. */
  function withComponent<Input extends { build: boolean; runtime: boolean }>(
    input: Input,
    componentId: string,
  ) {
    return sources.has(componentId) ? input : { ...input, build: false, runtime: true };
  }

  return (
    <div className="space-y-3 rounded-lg border p-4">
      <div className="grid gap-3 md:grid-cols-3">
        <label className="space-y-1 text-sm">
          Name
          <Input
            required
            value={environment.name}
            onChange={(e) => onChange({ ...environment, name: e.target.value })}
          />
        </label>
        <label className="space-y-1 text-sm">
          Cluster
          <NativeSelect
            className="w-full"
            required
            disabled={existing}
            value={environment.clusterId}
            onChange={(e) => onChange({ ...environment, clusterId: e.target.value })}
          >
            <NativeSelectOption value="">Select a cluster</NativeSelectOption>
            {clusters.map((cluster) => (
              <NativeSelectOption key={cluster.id} value={cluster.id}>
                {cluster.name}
              </NativeSelectOption>
            ))}
          </NativeSelect>
        </label>
        <label className="space-y-1 text-sm">
          Namespace
          <Input
            placeholder="Generated on save"
            readOnly={existing}
            value={environment.namespace}
            onChange={(e) => onChange({ ...environment, namespace: e.target.value })}
          />
        </label>
      </div>
      {components.map((component) => (
        <div key={component.id} className="grid items-end gap-3 md:grid-cols-3">
          <span className="text-sm">{component.name}</span>
          <label className="space-y-1 text-sm">
            Image override
            <Input
              placeholder={component.image ?? "Inherit"}
              value={environment.overrides[component.id]?.image ?? ""}
              onChange={(e) => override(component.id, { image: e.target.value || null })}
            />
          </label>
          <label className="space-y-1 text-sm">
            Replica override
            <Input
              type="number"
              min={0}
              max={65535}
              placeholder={String(component.replicas)}
              value={String(environment.overrides[component.id]?.replicas ?? "")}
              onChange={(e) =>
                override(component.id, {
                  replicas: e.target.value === "" ? null : e.target.valueAsNumber,
                })
              }
            />
          </label>
        </div>
      ))}
      <div className="flex flex-col gap-3 border-t pt-3">
        <div className="flex items-center justify-between gap-2">
          <h3 className="text-sm font-medium">Variables</h3>
          <Button
            type="button"
            variant="outline"
            disabled={!components.length || environment.variables.length >= 128}
            onClick={() =>
              onChange({
                ...environment,
                variables: [
                  ...environment.variables,
                  { componentId: "", name: "", value: "", build: false, runtime: true },
                ],
              })
            }
          >
            Add variable
          </Button>
        </div>
        {environment.variables.map((variable, index) => (
          <div key={index} className="flex flex-col gap-3 rounded-md border p-3">
            <div className="grid items-end gap-3 md:grid-cols-3">
              <label className="space-y-1 text-sm">
                Component
                <NativeSelect
                  required
                  className="w-full"
                  value={variable.componentId}
                  onChange={(event) =>
                    changeVariable(
                      index,
                      withComponent(
                        { ...variable, componentId: event.target.value },
                        event.target.value,
                      ),
                    )
                  }
                >
                  <NativeSelectOption value="">Select a component</NativeSelectOption>
                  {components.map(({ id, name }) => (
                    <NativeSelectOption key={id} value={id}>
                      {name}
                    </NativeSelectOption>
                  ))}
                </NativeSelect>
              </label>
              <label className="space-y-1 text-sm">
                Environment variable
                <Input
                  required
                  maxLength={128}
                  value={variable.name}
                  onChange={(event) =>
                    changeVariable(index, { ...variable, name: event.target.value })
                  }
                />
              </label>
              <label className="space-y-1 text-sm">
                Value
                <Input
                  value={variable.value}
                  onChange={(event) =>
                    changeVariable(index, { ...variable, value: event.target.value })
                  }
                />
              </label>
            </div>
            <div className="flex flex-wrap items-center justify-between gap-3">
              <UsageFields
                label={variable.name || "variable"}
                build={variable.build}
                runtime={variable.runtime}
                componentId={variable.componentId}
                sources={sources}
                onChange={(usage) => changeVariable(index, { ...variable, ...usage })}
              />
              <Button
                type="button"
                variant="outline"
                onClick={() =>
                  onChange({
                    ...environment,
                    variables: environment.variables.filter((_, position) => position !== index),
                  })
                }
              >
                Remove variable
              </Button>
            </div>
          </div>
        ))}
      </div>
      {(available.length > 0 || environment.secretBindings.length > 0) && (
        <div className="space-y-2 border-t pt-3">
          <div className="flex items-center justify-between gap-2">
            <h3 className="text-sm font-medium">Secret bindings</h3>
            <Button
              type="button"
              variant="outline"
              disabled={
                !available.length || !components.length || environment.secretBindings.length >= 64
              }
              onClick={() =>
                onChange({
                  ...environment,
                  secretBindings: [
                    ...environment.secretBindings,
                    {
                      componentId: "",
                      variable: "",
                      secretId: "",
                      build: false,
                      runtime: true,
                      buildMode: "secret",
                    },
                  ],
                })
              }
            >
              Bind secret
            </Button>
          </div>
          {environment.secretBindings.map((binding, index) => (
            <div key={index} className="flex flex-col gap-3 rounded-md border p-3">
              <div className="grid items-end gap-3 md:grid-cols-3">
                <label className="space-y-1 text-sm">
                  Component
                  <NativeSelect
                    required
                    className="w-full"
                    value={binding.componentId}
                    onChange={(event) => {
                      const next = withComponent(
                        { ...binding, componentId: event.target.value },
                        event.target.value,
                      );
                      changeBinding(index, next.build ? next : { ...next, buildMode: "secret" });
                    }}
                  >
                    <NativeSelectOption value="">Select a component</NativeSelectOption>
                    {components.map(({ id, name }) => (
                      <NativeSelectOption key={id} value={id}>
                        {name}
                      </NativeSelectOption>
                    ))}
                  </NativeSelect>
                </label>
                <label className="space-y-1 text-sm">
                  Environment variable
                  <Input
                    required
                    maxLength={128}
                    value={binding.variable}
                    onChange={(event) =>
                      changeBinding(index, { ...binding, variable: event.target.value })
                    }
                  />
                </label>
                <label className="space-y-1 text-sm">
                  Secret
                  <NativeSelect
                    required
                    className="w-full"
                    value={binding.secretId}
                    onChange={(event) =>
                      changeBinding(index, { ...binding, secretId: event.target.value })
                    }
                  >
                    <NativeSelectOption value="">Select a secret</NativeSelectOption>
                    {available.map(({ id, name, environmentId }) => (
                      <NativeSelectOption key={id} value={id}>
                        {name} · {environmentId ? "Environment" : "Application"}
                      </NativeSelectOption>
                    ))}
                  </NativeSelect>
                </label>
              </div>
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div className="flex flex-wrap items-center gap-4">
                  <UsageFields
                    label={binding.variable || "secret binding"}
                    build={binding.build}
                    runtime={binding.runtime}
                    componentId={binding.componentId}
                    sources={sources}
                    onChange={(usage) =>
                      changeBinding(index, {
                        ...binding,
                        ...usage,
                        buildMode: usage.build ? binding.buildMode : "secret",
                      })
                    }
                  />
                  {binding.build && (
                    <NativeSelect
                      aria-label={`Build mode for ${binding.variable || "secret binding"}`}
                      value={binding.buildMode}
                      onChange={(event) =>
                        changeBinding(index, {
                          ...binding,
                          buildMode: event.target.value === "argument" ? "argument" : "secret",
                        })
                      }
                    >
                      <NativeSelectOption value="secret">BuildKit secret</NativeSelectOption>
                      <NativeSelectOption value="argument">Build argument</NativeSelectOption>
                    </NativeSelect>
                  )}
                </div>
                <Button
                  type="button"
                  variant="outline"
                  onClick={() =>
                    onChange({
                      ...environment,
                      secretBindings: environment.secretBindings.filter(
                        (_, position) => position !== index,
                      ),
                    })
                  }
                >
                  Remove binding
                </Button>
              </div>
              {binding.build && binding.buildMode === "argument" && (
                <Alert>
                  <AlertDescription>
                    The value stays readable in the image layers and history.
                  </AlertDescription>
                </Alert>
              )}
            </div>
          ))}
        </div>
      )}
      <RouteFields
        routes={environment.routes}
        endpoints={endpoints}
        domains={domains.filter(({ clusterId }) => clusterId === environment.clusterId)}
        onChange={(routes) => onChange({ ...environment, routes })}
      />
      <Button type="button" variant="outline" onClick={onRemove}>
        Remove environment
      </Button>
    </div>
  );
}

/**
 * The Build and Runtime switches of a variable or a secret binding. The last
 * switch on cannot be turned off, and Build needs a component with a Git source.
 */
function UsageFields({
  label,
  build,
  runtime,
  componentId,
  sources,
  onChange,
}: {
  label: string;
  build: boolean;
  runtime: boolean;
  componentId: string;
  sources: Set<string>;
  onChange: (usage: { build: boolean; runtime: boolean }) => void;
}) {
  const id = useId();
  const buildable = sources.has(componentId);
  return (
    <div className="flex flex-wrap items-center gap-4">
      <Field orientation="horizontal" className="w-auto">
        <Switch
          id={`${id}-build`}
          aria-label={`Use ${label} at build time`}
          checked={build}
          disabled={(!buildable && !build) || (build && !runtime)}
          onCheckedChange={(checked) => onChange({ build: checked, runtime })}
        />
        <FieldLabel htmlFor={`${id}-build`}>Build</FieldLabel>
      </Field>
      <Field orientation="horizontal" className="w-auto">
        <Switch
          id={`${id}-runtime`}
          aria-label={`Use ${label} at run time`}
          checked={runtime}
          disabled={runtime && !build}
          onCheckedChange={(checked) => onChange({ build, runtime: checked })}
        />
        <FieldLabel htmlFor={`${id}-runtime`}>Runtime</FieldLabel>
      </Field>
      {componentId && !buildable && (
        <p className="text-muted-foreground text-xs">Build needs a Git source.</p>
      )}
    </div>
  );
}
