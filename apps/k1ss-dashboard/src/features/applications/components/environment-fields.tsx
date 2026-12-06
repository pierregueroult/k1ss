import { Button } from "@k1ss/components/button";
import { Input } from "@k1ss/components/input";

import type { Component, Environment, Secret } from "../schemas";

type Props = {
  environment: Environment;
  components: Component[];
  clusters: { id: string; name: string }[];
  existing: boolean;
  secrets: Secret[];
  onChange: (environment: Environment) => void;
  onRemove: () => void;
};

export function EnvironmentFields({
  environment,
  components,
  clusters,
  existing,
  secrets,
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

  function changeBinding(index: number, binding: Environment["secretBindings"][number]) {
    onChange({
      ...environment,
      secretBindings: environment.secretBindings.map((item, position) =>
        position === index ? binding : item,
      ),
    });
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
          <select
            className="bg-background block h-9 w-full rounded-md border px-2"
            required
            disabled={existing}
            value={environment.clusterId}
            onChange={(e) => onChange({ ...environment, clusterId: e.target.value })}
          >
            <option value="">Select a cluster</option>
            {clusters.map((cluster) => (
              <option key={cluster.id} value={cluster.id}>
                {cluster.name}
              </option>
            ))}
          </select>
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
      {(available.length > 0 || environment.secretBindings.length > 0) && (
        <div className="space-y-2 border-t pt-3">
          <div className="flex items-center justify-between gap-2">
            <h3 className="text-sm font-medium">Secret bindings</h3>
            <Button
              type="button"
              variant="outline"
              disabled={
                !available.length || !components.length || environment.secretBindings.length >= 16
              }
              onClick={() =>
                onChange({
                  ...environment,
                  secretBindings: [
                    ...environment.secretBindings,
                    { componentId: "", variable: "", secretId: "" },
                  ],
                })
              }
            >
              Bind secret
            </Button>
          </div>
          {environment.secretBindings.map((binding, index) => (
            <div key={index} className="grid items-end gap-3 md:grid-cols-4">
              <label className="space-y-1 text-sm">
                Component
                <select
                  required
                  className="bg-background block h-9 w-full rounded-md border px-2"
                  value={binding.componentId}
                  onChange={(event) =>
                    changeBinding(index, { ...binding, componentId: event.target.value })
                  }
                >
                  <option value="">Select a component</option>
                  {components.map(({ id, name }) => (
                    <option key={id} value={id}>
                      {name}
                    </option>
                  ))}
                </select>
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
                <select
                  required
                  className="bg-background block h-9 w-full rounded-md border px-2"
                  value={binding.secretId}
                  onChange={(event) =>
                    changeBinding(index, { ...binding, secretId: event.target.value })
                  }
                >
                  <option value="">Select a secret</option>
                  {available.map(({ id, name, environmentId }) => (
                    <option key={id} value={id}>
                      {name} · {environmentId ? "Environment" : "Application"}
                    </option>
                  ))}
                </select>
              </label>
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
          ))}
        </div>
      )}
      <Button type="button" variant="outline" onClick={onRemove}>
        Remove environment
      </Button>
    </div>
  );
}
