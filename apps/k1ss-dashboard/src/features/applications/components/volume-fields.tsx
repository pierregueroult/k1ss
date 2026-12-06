import { Button } from "@k1ss/components/button";
import { Input } from "@k1ss/components/input";

import type { Component, Volume } from "../schemas";

type Props = {
  components: Component[];
  volumes: Volume[];
  onChange: (volumes: Volume[]) => void;
};

export function VolumeFields({ components, volumes, onChange }: Props) {
  function change(volume: Volume) {
    onChange(volumes.map((item) => (item.id === volume.id ? volume : item)));
  }

  return (
    <section className="space-y-3">
      <div className="flex items-center justify-between gap-3">
        <h2 className="font-medium">Persistent volumes</h2>
        <Button
          type="button"
          variant="outline"
          disabled={volumes.length >= 20}
          onClick={() =>
            onChange([
              ...volumes,
              { id: crypto.randomUUID(), name: "", sizeMib: 1024, mount: null },
            ])
          }
        >
          Add volume
        </Button>
      </div>
      {volumes.map((volume) => (
        <div key={volume.id} className="grid items-end gap-3 rounded-lg border p-4 md:grid-cols-5">
          <label className="space-y-1 text-sm">
            Volume name
            <Input
              required
              maxLength={128}
              value={volume.name}
              onChange={(event) => change({ ...volume, name: event.target.value })}
            />
          </label>
          <label className="space-y-1 text-sm">
            Size (MiB)
            <Input
              required
              type="number"
              min={1}
              max={1048576}
              value={Number.isNaN(volume.sizeMib) ? "" : String(volume.sizeMib)}
              onChange={(event) => change({ ...volume, sizeMib: event.target.valueAsNumber })}
            />
          </label>
          <label className="space-y-1 text-sm">
            Mount on
            <select
              className="bg-background block h-9 w-full rounded-md border px-2"
              value={volume.mount?.componentId ?? ""}
              onChange={(event) =>
                change({
                  ...volume,
                  mount: event.target.value
                    ? {
                        componentId: event.target.value,
                        path: volume.mount?.path ?? "/data",
                        readOnly: volume.mount?.readOnly ?? false,
                      }
                    : null,
                })
              }
            >
              <option value="">Detached</option>
              {components
                .filter(({ kind }) => kind === "stateful")
                .map(({ id, name }) => (
                  <option key={id} value={id}>
                    {name}
                  </option>
                ))}
            </select>
          </label>
          {volume.mount && (
            <div className="space-y-2">
              <label className="space-y-1 text-sm">
                Mount path
                <Input
                  required
                  value={volume.mount.path}
                  onChange={(event) =>
                    volume.mount &&
                    change({ ...volume, mount: { ...volume.mount, path: event.target.value } })
                  }
                />
              </label>
              <label className="flex items-center gap-2 text-sm">
                <input
                  type="checkbox"
                  checked={volume.mount.readOnly}
                  onChange={(event) =>
                    volume.mount &&
                    change({
                      ...volume,
                      mount: { ...volume.mount, readOnly: event.target.checked },
                    })
                  }
                />
                Read only
              </label>
            </div>
          )}
          <Button
            type="button"
            variant="outline"
            onClick={() => onChange(volumes.filter(({ id }) => id !== volume.id))}
          >
            Remove from configuration
          </Button>
        </div>
      ))}
    </section>
  );
}
