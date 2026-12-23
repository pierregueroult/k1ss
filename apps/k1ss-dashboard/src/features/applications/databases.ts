import type { Proposal } from "../repositories/schemas";
import {
  CONNECTION_DEFAULTS,
  POSTGRES_DATA_PATH,
  POSTGRES_PORT,
  configurationSchema,
  connectionSettings,
  type Component,
  type Configuration,
  type Connection,
  type ConnectionKey,
  type ConnectionVariable,
  type Postgres,
} from "./schemas";

export { connectionSettings };

export const DEFAULT_POSTGRES_VERSION = 18;
export const DEFAULT_DATABASE_SIZE_MIB = 1024;

/** `base`, or `base-2`, `base-3`… when the name is taken. */
export function uniqueName(base: string, taken: Iterable<string>) {
  const names = new Set(taken);
  if (!names.has(base)) return base;
  let index = 2;
  while (names.has(`${base}-${index}`)) index += 1;
  return `${base}-${index}`;
}

/** A PostgreSQL database or user name derived from free text: `Hôtel Vaulnaire` gives `hotel_vaulnaire`. */
export function postgresIdentifier(text: string) {
  const name = text
    .normalize("NFD")
    .replace(/\p{Diacritic}/gu, "")
    .toLowerCase()
    .trim()
    .replace(/[^a-z0-9_]+/g, "_")
    .replace(/^_+|_+$/g, "");
  if (!name) return "app";
  return (/^[0-9]/.test(name) ? `_${name}` : name).slice(0, 63);
}

/** Adds a Git service per proposal, with a TCP endpoint when the port is known. */
export function addProposals(
  configuration: Configuration,
  repository: string,
  branch: string,
  proposals: Proposal[],
): Configuration {
  const componentNames = configuration.components.map(({ name }) => name);
  const endpointNames = configuration.network.endpoints.map(({ name }) => name);
  const components: Component[] = [];
  const endpoints: Configuration["network"]["endpoints"] = [];
  for (const proposal of proposals) {
    const name = uniqueName(proposal.name, componentNames);
    componentNames.push(name);
    const component: Component = {
      id: crypto.randomUUID(),
      name,
      kind: "service",
      image: null,
      git: { repository, branch, context: proposal.context, dockerfile: proposal.dockerfile },
      replicas: 1,
    };
    components.push(component);
    if (proposal.port === null) continue;
    const endpointName = uniqueName(name, endpointNames);
    endpointNames.push(endpointName);
    endpoints.push({
      id: crypto.randomUUID(),
      name: endpointName,
      componentId: component.id,
      port: proposal.port,
      protocol: "tcp",
    });
  }
  return {
    ...configuration,
    components: [...configuration.components, ...components],
    network: {
      ...configuration.network,
      endpoints: [...configuration.network.endpoints, ...endpoints],
    },
  };
}

/**
 * Adds a PostgreSQL database: a Stateful component, its endpoint on TCP 5432
 * and a writable data volume. The password secret is left to the server.
 */
export function addDatabase(configuration: Configuration): Configuration {
  const id = crypto.randomUUID();
  const name = uniqueName(
    "postgres",
    configuration.components.map((component) => component.name),
  );
  const identifier = postgresIdentifier(configuration.name);
  return {
    ...configuration,
    components: [
      ...configuration.components,
      {
        id,
        name,
        kind: "stateful",
        image: null,
        replicas: 1,
        postgres: { version: DEFAULT_POSTGRES_VERSION, database: identifier, user: identifier },
      },
    ],
    network: {
      ...configuration.network,
      endpoints: [
        ...configuration.network.endpoints,
        {
          id: crypto.randomUUID(),
          name: uniqueName(
            name,
            configuration.network.endpoints.map((endpoint) => endpoint.name),
          ),
          componentId: id,
          port: POSTGRES_PORT,
          protocol: "tcp",
        },
      ],
    },
    volumes: [
      ...configuration.volumes,
      {
        id: crypto.randomUUID(),
        name: uniqueName(
          `${name}-data`,
          configuration.volumes.map((volume) => volume.name),
        ),
        sizeMib: DEFAULT_DATABASE_SIZE_MIB,
        mount: { componentId: id, path: POSTGRES_DATA_PATH, readOnly: false },
      },
    ],
  };
}

/**
 * Applies a change to one variable of a connection and keeps only the
 * variables that differ from their default: a connection back to its
 * defaults loses the `variables` key.
 */
export function changeConnectionVariable(
  connection: Connection,
  key: ConnectionKey,
  change: Partial<Omit<ConnectionVariable, "key">>,
): Connection {
  const variables = connectionSettings(connection)
    .map((setting) => {
      if (setting.key !== key) return setting;
      const next = { ...setting, ...change };
      return { ...next, build: next.enabled && next.build };
    })
    .filter(
      (setting) =>
        setting.name !== CONNECTION_DEFAULTS.find(({ key }) => key === setting.key)?.name ||
        !setting.enabled ||
        setting.build,
    );
  const { variables: _previous, ...rest } = connection;
  return variables.length ? { ...rest, variables } : rest;
}

/** The value of `DATABASE_URL` with `••••` for the password, or null when it is disabled. */
export function databaseUrlPreview(
  settings: ConnectionVariable[],
  postgres: Postgres,
  endpointId: string,
) {
  if (!settings.some(({ key, enabled }) => key === "databaseUrl" && enabled)) return null;
  const host = `endpoint-${endpointId.replaceAll("-", "")}`;
  return `postgresql://${postgres.user}:••••@${host}:${POSTGRES_PORT}/${postgres.database}`;
}

/** The database component behind an endpoint, if any. */
export function databaseBehind(configuration: Configuration, endpointId: string) {
  const owner = configuration.network.endpoints.find(({ id }) => id === endpointId)?.componentId;
  return configuration.components.find(({ id, postgres }) => id === owner && postgres);
}

/** The IDs of the secrets that hold a database password. */
export function passwordSecretIds(configuration: Configuration) {
  return new Set(
    configuration.components.flatMap(({ postgres }) =>
      postgres?.passwordSecretId ? [postgres.passwordSecretId] : [],
    ),
  );
}

export type ErrorTargets = { components: string[]; connections: string[] };

const FROZEN = "The PostgreSQL settings of an existing database cannot change";
/** Rendered by no database card nor connection: always shown at the top of the form. */
const UNTARGETED = ["Connection variables need an endpoint of a PostgreSQL component"];

/**
 * The database components or connections to a database a save error is
 * about, found from the client rules that give the same message, so that the
 * form shows it under them; null when it cannot tell, and the form shows it
 * at the top.
 */
export function errorTargets(
  message: string,
  configuration: Configuration,
  saved?: Configuration,
): ErrorTargets | null {
  if (UNTARGETED.includes(message)) return null;
  const parsed = configurationSchema.safeParse(configuration);
  const issues = parsed.success
    ? []
    : parsed.error.issues.filter((issue) => issue.message === message);
  const components = new Set<string>();
  const connections = new Set<string>();
  for (const { path } of issues) {
    const [scope, index, kind, position] = path;
    if (scope === "components" && typeof index === "number") {
      const component = configuration.components[index];
      if (component?.postgres) components.add(component.id);
    }
    if (scope === "network" && index === "connections" && typeof kind === "number") {
      const connection = configuration.network.connections[kind];
      if (
        connection &&
        position === "variables" &&
        databaseBehind(configuration, connection.endpointId)
      )
        connections.add(connection.id);
    }
  }
  if (message === FROZEN && saved)
    for (const component of configuration.components) {
      const before = saved.components.find(({ id }) => id === component.id)?.postgres;
      if (before && JSON.stringify(before) !== JSON.stringify(component.postgres))
        components.add(component.id);
    }
  return components.size || connections.size
    ? { components: [...components], connections: [...connections] }
    : null;
}
