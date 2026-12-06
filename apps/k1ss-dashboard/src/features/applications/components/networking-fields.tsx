import { Button } from "@k1ss/components/button";
import { Input } from "@k1ss/components/input";

import type { Component, Network } from "../schemas";

type Props = {
  components: Component[];
  network: Network;
  onChange: (network: Network) => void;
};

const selectClass = "bg-background block h-9 w-full rounded-md border px-2";

export function NetworkingFields({ components, network, onChange }: Props) {
  function changeEndpoint(endpoint: Network["endpoints"][number]) {
    onChange({
      endpoints: network.endpoints.map((current) =>
        current.id === endpoint.id ? endpoint : current,
      ),
      connections: network.connections.filter(
        (connection) =>
          connection.endpointId !== endpoint.id || connection.sourceId !== endpoint.componentId,
      ),
    });
  }

  function removeEndpoint(id: string) {
    onChange({
      endpoints: network.endpoints.filter((endpoint) => endpoint.id !== id),
      connections: network.connections.filter((connection) => connection.endpointId !== id),
    });
  }

  function changeConnection(connection: Network["connections"][number]) {
    onChange({
      ...network,
      connections: network.connections.map((current) =>
        current.id === connection.id ? connection : current,
      ),
    });
  }

  return (
    <section className="space-y-4">
      <div className="flex items-center justify-between gap-3">
        <h2 className="font-medium">Internal endpoints</h2>
        <Button
          type="button"
          variant="outline"
          disabled={!components.length || network.endpoints.length >= 30}
          onClick={() =>
            onChange({
              ...network,
              endpoints: [
                ...network.endpoints,
                {
                  id: crypto.randomUUID(),
                  name: "",
                  componentId: "",
                  port: 8080,
                  protocol: "tcp",
                },
              ],
            })
          }
        >
          Add endpoint
        </Button>
      </div>
      {network.endpoints.map((endpoint) => (
        <div
          key={endpoint.id}
          className="grid items-end gap-3 rounded-lg border p-4 md:grid-cols-5"
        >
          <label className="space-y-1 text-sm">
            Endpoint name
            <Input
              required
              maxLength={128}
              value={endpoint.name}
              onChange={(event) => changeEndpoint({ ...endpoint, name: event.target.value })}
            />
          </label>
          <label className="space-y-1 text-sm">
            Destination component
            <select
              className={selectClass}
              required
              value={endpoint.componentId}
              onChange={(event) => changeEndpoint({ ...endpoint, componentId: event.target.value })}
            >
              <option value="">Select a component</option>
              {components.map((component) => (
                <option key={component.id} value={component.id}>
                  {component.name}
                </option>
              ))}
            </select>
          </label>
          <label className="space-y-1 text-sm">
            Port
            <Input
              required
              type="number"
              min={1}
              max={65535}
              value={Number.isNaN(endpoint.port) ? "" : String(endpoint.port)}
              onChange={(event) =>
                changeEndpoint({ ...endpoint, port: event.target.valueAsNumber })
              }
            />
          </label>
          <label className="space-y-1 text-sm">
            Protocol
            <select
              className={selectClass}
              value={endpoint.protocol}
              onChange={(event) =>
                changeEndpoint({
                  ...endpoint,
                  protocol: event.target.value === "udp" ? "udp" : "tcp",
                })
              }
            >
              <option value="tcp">TCP</option>
              <option value="udp">UDP</option>
            </select>
          </label>
          <Button type="button" variant="outline" onClick={() => removeEndpoint(endpoint.id)}>
            Remove endpoint
          </Button>
        </div>
      ))}
      <div className="flex items-center justify-between gap-3">
        <h2 className="font-medium">Allowed connections</h2>
        <Button
          type="button"
          variant="outline"
          disabled={
            components.length < 2 || !network.endpoints.length || network.connections.length >= 60
          }
          onClick={() =>
            onChange({
              ...network,
              connections: [
                ...network.connections,
                { id: crypto.randomUUID(), sourceId: "", endpointId: "" },
              ],
            })
          }
        >
          Add connection
        </Button>
      </div>
      {network.connections.map((connection) => {
        const destination = network.endpoints.find(
          ({ id }) => id === connection.endpointId,
        )?.componentId;
        return (
          <div
            key={connection.id}
            className="grid items-end gap-3 rounded-lg border p-4 md:grid-cols-3"
          >
            <label className="space-y-1 text-sm">
              Source component
              <select
                className={selectClass}
                required
                value={connection.sourceId}
                onChange={(event) =>
                  changeConnection({ ...connection, sourceId: event.target.value })
                }
              >
                <option value="">Select a component</option>
                {components
                  .filter(({ id }) => id !== destination)
                  .map((component) => (
                    <option key={component.id} value={component.id}>
                      {component.name}
                    </option>
                  ))}
              </select>
            </label>
            <label className="space-y-1 text-sm">
              Destination endpoint
              <select
                className={selectClass}
                required
                value={connection.endpointId}
                onChange={(event) =>
                  changeConnection({ ...connection, endpointId: event.target.value })
                }
              >
                <option value="">Select an endpoint</option>
                {network.endpoints
                  .filter(({ componentId }) => componentId !== connection.sourceId)
                  .map((endpoint) => (
                    <option key={endpoint.id} value={endpoint.id}>
                      {endpoint.name} · {endpoint.port}/{endpoint.protocol}
                    </option>
                  ))}
              </select>
            </label>
            <Button
              type="button"
              variant="outline"
              onClick={() =>
                onChange({
                  ...network,
                  connections: network.connections.filter(({ id }) => id !== connection.id),
                })
              }
            >
              Remove connection
            </Button>
          </div>
        );
      })}
    </section>
  );
}
