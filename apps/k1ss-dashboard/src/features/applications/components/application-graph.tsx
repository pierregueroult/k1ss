import { Button } from "@k1ss/components/button";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  Background,
  Controls,
  MiniMap,
  ReactFlow,
  MarkerType,
  Position,
  useNodesState,
  type Connection,
  type Edge,
  type Node,
} from "@xyflow/react";
import { useCallback, useMemo, useState } from "react";

import "@xyflow/react/dist/style.css";

import { RequestError } from "../../auth/components/forms";
import { applicationsApi, applicationsQuery, layoutQuery, type ApplicationLayout } from "../api";
import type { Configuration, Revision } from "../schemas";

type Props = { sessionId: string; revision: Revision; canManage: boolean };

export function ApplicationGraph(props: Props) {
  const { sessionId, revision } = props;
  const query = useQuery(layoutQuery(sessionId, revision.applicationId));
  return (
    <section className="space-y-2">
      <h2 className="font-medium">Application graph</h2>
      <RequestError error={query.error} />
      {query.data && <Canvas key={revision.number} {...props} layout={query.data} />}
    </section>
  );
}

function Canvas({ sessionId, revision, layout, canManage }: Props & { layout: ApplicationLayout }) {
  const client = useQueryClient();
  const configuration = revision.configuration;
  const [nodes, , onNodesChange] = useNodesState(graphNodes(configuration, layout));
  const [connections, setConnections] = useState(configuration.network.connections);
  const [generation, setGeneration] = useState(layout.generation);
  const [selected, setSelected] = useState<string[]>([]);

  const saveLayout = useMutation({
    mutationFn: () =>
      applicationsApi.saveLayout(revision.applicationId, {
        generation,
        positions: Object.fromEntries(nodes.map(({ id, position }) => [id, position])),
      }),
    onSuccess: (value) => {
      setGeneration(value.generation);
      client.setQueryData(layoutQuery(sessionId, revision.applicationId).queryKey, value);
    },
  });
  const saveConnections = useMutation({
    mutationFn: () =>
      applicationsApi.save(
        {
          ...configuration,
          network: { ...configuration.network, connections },
        },
        revision,
      ),
    onSuccess: async () => {
      await client.invalidateQueries({ queryKey: applicationsQuery(sessionId).queryKey });
    },
  });

  function valid(connection: Pick<Connection, "source" | "target">) {
    const source = configuration.components.find(
      ({ id }) => connection.source === `component-${id}`,
    );
    const target = configuration.network.endpoints.find(
      ({ id }) => connection.target === `endpoint-${id}`,
    );
    return (
      !!source &&
      !!target &&
      source.id !== target.componentId &&
      connections.length < 60 &&
      !connections.some(
        ({ sourceId, endpointId }) => source.id === sourceId && target.id === endpointId,
      )
    );
  }
  function connect(connection: Connection) {
    if (!canManage || !valid(connection)) return;
    setConnections([
      ...connections,
      {
        id: crypto.randomUUID(),
        sourceId: connection.source.slice(10),
        endpointId: connection.target.slice(9),
      },
    ]);
  }

  const selectEdges = useCallback(({ edges }: { edges: Edge[] }) => {
    const ids = edges.map(({ id }) => id);
    setSelected((current) =>
      current.length === ids.length && current.every((id, index) => id === ids[index])
        ? current
        : ids,
    );
  }, []);

  const edges = useMemo<Edge[]>(
    () => [
      ...connections.map(({ id, sourceId, endpointId }) => ({
        id,
        source: `component-${sourceId}`,
        target: `endpoint-${endpointId}`,
        markerEnd: { type: MarkerType.ArrowClosed },
        label: "Connection",
      })),
      ...configuration.network.endpoints.map(({ id, componentId }) => ({
        id: `route-${id}`,
        source: `endpoint-${id}`,
        target: `component-${componentId}`,
        type: "straight",
        selectable: false,
        deletable: false,
        label: "Service",
        style: { strokeDasharray: "5 4" },
      })),
      ...configuration.volumes.flatMap(({ id, mount }) =>
        mount
          ? [
              {
                id: `mount-${id}`,
                source: `volume-${id}`,
                target: `component-${mount.componentId}`,
                type: "straight",
                selectable: false,
                deletable: false,
                label: "Mount",
                style: { strokeDasharray: "2 4" },
              },
            ]
          : [],
      ),
    ],
    [configuration, connections],
  );

  return (
    <>
      <RequestError error={saveLayout.error ?? saveConnections.error} />
      <div
        className="h-[32rem] min-w-0 overflow-hidden rounded-lg border"
        aria-label="Application topology"
      >
        <ReactFlow
          nodes={nodes}
          edges={edges}
          fitView
          onNodesChange={onNodesChange}
          onConnect={connect}
          isValidConnection={valid}
          nodesDraggable={canManage}
          nodesConnectable={canManage}
          deleteKeyCode={null}
          onSelectionChange={selectEdges}
        >
          <Background />
          <Controls />
          <MiniMap pannable zoomable />
        </ReactFlow>
      </div>
      {canManage && (
        <div className="flex flex-wrap gap-2">
          <Button
            size="sm"
            variant="outline"
            disabled={saveLayout.isPending}
            onClick={() => saveLayout.mutate()}
          >
            Save layout
          </Button>
          <Button
            size="sm"
            variant="outline"
            disabled={!selected.some((id) => connections.some((edge) => edge.id === id))}
            onClick={() => setConnections(connections.filter(({ id }) => !selected.includes(id)))}
          >
            Remove selected connections
          </Button>
          <Button
            size="sm"
            disabled={
              saveConnections.isPending || connections === configuration.network.connections
            }
            onClick={() => saveConnections.mutate()}
          >
            Save connections
          </Button>
        </div>
      )}
    </>
  );
}

function graphNodes(config: Configuration, layout: ApplicationLayout): Node[] {
  const groups = [
    config.components.map(({ id, name, kind }) => ({ id: `component-${id}`, name, kind })),
    config.network.endpoints.map(({ id, name, port, protocol }) => ({
      id: `endpoint-${id}`,
      name,
      kind: `${port}/${protocol}`,
    })),
    config.volumes.map(({ id, name, sizeMib }) => ({
      id: `volume-${id}`,
      name,
      kind: `${sizeMib} MiB`,
    })),
  ];
  return groups.flatMap((group, column) =>
    group.map(({ id, name, kind }, index) => ({
      id,
      data: { label: `${name} · ${kind}` },
      position: layout.positions[id] ?? { x: column * 260, y: index * 90 },
      sourcePosition: Position.Right,
      targetPosition: Position.Left,
      deletable: false,
    })),
  );
}
