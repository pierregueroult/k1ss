import { Button } from "@k1ss/components/button";
import { Field, FieldError, FieldLabel } from "@k1ss/components/field";
import { Input } from "@k1ss/components/input";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupInput,
  InputGroupText,
} from "@k1ss/components/input-group";
import { NativeSelect, NativeSelectOption } from "@k1ss/components/native-select";
import { useId, useState } from "react";

import {
  domainStatusLabels,
  hostnameFrom,
  hostnameSchema,
  pathSchema,
  splitHostname,
  subdomainError,
  type Domain,
} from "../../domains/schemas";
import type { Network, Route } from "../schemas";

const MAX_ROUTES = 32;
/** The value of the name select for a hostname outside the cluster's domains. */
const CUSTOM = "";

type Props = {
  routes: Route[];
  endpoints: Network["endpoints"];
  /** The domains of the environment's cluster. */
  domains: Domain[];
  onChange: (routes: Route[]) => void;
};

/** The public routes of an environment: a TCP endpoint served on a hostname and a path. */
export function RouteFields({ routes, endpoints, domains, onChange }: Props) {
  const tcp = endpoints.filter(({ protocol }) => protocol === "tcp");
  const verified = domains.filter(({ status }) => status === "verified");

  function change(route: Route) {
    onChange(routes.map((item) => (item.id === route.id ? route : item)));
  }

  return (
    <div className="flex flex-col gap-3 border-t pt-3">
      <div className="flex items-center justify-between gap-2">
        <h3 className="text-sm font-medium">Public routes</h3>
        <Button
          type="button"
          variant="outline"
          disabled={!tcp.length || routes.length >= MAX_ROUTES}
          onClick={() =>
            onChange([
              ...routes,
              {
                id: crypto.randomUUID(),
                endpointId: tcp.length === 1 ? (tcp[0]?.id ?? "") : "",
                hostname: "",
                path: "/",
              },
            ])
          }
        >
          Add route
        </Button>
      </div>
      {!tcp.length && (
        <p className="text-muted-foreground text-xs">
          Add a TCP endpoint to serve a component on a public hostname.
        </p>
      )}
      {routes.length > 0 && verified.length === 0 && (
        <p className="text-muted-foreground text-xs">
          No verified domain in this cluster: use a custom hostname, or add a domain on the Domains
          page.
        </p>
      )}
      {routes.map((route) => (
        <RouteRow
          // The domains load after the form: a new list reopens the row on its domain.
          key={`${route.id} ${domains.map(({ name }) => name).join(" ")}`}
          route={route}
          endpoints={tcp}
          domains={domains}
          verified={verified.map(({ name }) => name)}
          onChange={change}
          onRemove={() => onChange(routes.filter(({ id }) => id !== route.id))}
        />
      ))}
    </div>
  );
}

function RouteRow({
  route,
  endpoints,
  domains,
  verified,
  onChange,
  onRemove,
}: {
  route: Route;
  endpoints: Network["endpoints"];
  domains: Domain[];
  verified: string[];
  onChange: (route: Route) => void;
  onRemove: () => void;
}) {
  const id = useId();
  const names = domains.map(({ name }) => name);
  // A saved hostname opens on its domain; a new route on the first verified domain.
  const [domain, setDomain] = useState(() =>
    route.hostname
      ? (splitHostname(route.hostname, names).domain ?? CUSTOM)
      : (verified[0] ?? CUSTOM),
  );
  const parts = splitHostname(route.hostname, domain ? [domain] : []);
  const subdomain = parts.domain ? parts.subdomain : "";
  const nameError = domain
    ? subdomain && subdomainError(subdomain, domain)
    : route.hostname && hostnameSchema.safeParse(route.hostname).error?.issues[0]?.message;
  const pathError = pathSchema.safeParse(route.path).error?.issues[0]?.message;
  const selected = domains.find(({ name }) => name === domain);

  /** Keeps the subdomain across domains; a custom hostname keeps the full name. */
  function chooseDomain(next: string) {
    setDomain(next);
    if (next !== CUSTOM)
      onChange({ ...route, hostname: hostnameFrom(domain ? subdomain : "", next) });
  }

  return (
    <div className="flex flex-col gap-3 rounded-md border p-3">
      <div className="grid items-start gap-3 md:grid-cols-2 xl:grid-cols-4">
        <Field>
          <FieldLabel htmlFor={`${id}-endpoint`}>Endpoint</FieldLabel>
          <NativeSelect
            id={`${id}-endpoint`}
            required
            className="w-full"
            value={route.endpointId}
            onChange={(event) => onChange({ ...route, endpointId: event.target.value })}
          >
            <NativeSelectOption value="">Select an endpoint</NativeSelectOption>
            {endpoints.map((endpoint) => (
              <NativeSelectOption key={endpoint.id} value={endpoint.id}>
                {endpoint.name} · {endpoint.port}/tcp
              </NativeSelectOption>
            ))}
          </NativeSelect>
        </Field>
        <Field>
          <FieldLabel htmlFor={`${id}-domain`}>Domain</FieldLabel>
          <NativeSelect
            id={`${id}-domain`}
            className="w-full"
            value={domain}
            onChange={(event) => chooseDomain(event.target.value)}
          >
            {domains
              .filter(({ name, status }) => status === "verified" || name === domain)
              .map(({ name, status }) => (
                <NativeSelectOption key={name} value={name}>
                  {status === "verified" ? name : `${name} (${domainStatusLabels[status]})`}
                </NativeSelectOption>
              ))}
            <NativeSelectOption value={CUSTOM}>Custom hostname</NativeSelectOption>
          </NativeSelect>
        </Field>
        <Field data-invalid={Boolean(nameError)}>
          <FieldLabel htmlFor={`${id}-name`}>{domain ? "Subdomain" : "Hostname"}</FieldLabel>
          {domain ? (
            <InputGroup>
              <InputGroupInput
                id={`${id}-name`}
                required
                placeholder="www"
                autoComplete="off"
                spellCheck={false}
                aria-describedby={`${id}-suffix`}
                aria-invalid={Boolean(nameError)}
                value={subdomain}
                onChange={(event) =>
                  onChange({ ...route, hostname: hostnameFrom(event.target.value, domain) })
                }
              />
              <InputGroupAddon align="inline-end">
                <InputGroupText id={`${id}-suffix`}>.{domain}</InputGroupText>
              </InputGroupAddon>
            </InputGroup>
          ) : (
            <Input
              id={`${id}-name`}
              required
              placeholder="app.example.com"
              autoComplete="off"
              spellCheck={false}
              aria-invalid={Boolean(nameError)}
              value={route.hostname}
              onChange={(event) => onChange({ ...route, hostname: event.target.value })}
            />
          )}
          {nameError && <FieldError>{nameError}</FieldError>}
          {selected && selected.status !== "verified" && (
            <p className="text-muted-foreground text-xs">
              This domain is not verified: new routes need a verified domain.
            </p>
          )}
        </Field>
        <Field data-invalid={Boolean(pathError)}>
          <FieldLabel htmlFor={`${id}-path`}>Path</FieldLabel>
          <Input
            id={`${id}-path`}
            placeholder="/"
            autoComplete="off"
            spellCheck={false}
            maxLength={256}
            aria-invalid={Boolean(pathError)}
            value={route.path}
            onChange={(event) => onChange({ ...route, path: event.target.value })}
          />
          {pathError && <FieldError>{pathError}</FieldError>}
        </Field>
      </div>
      <div className="flex justify-end">
        <Button
          type="button"
          variant="outline"
          aria-label={route.hostname ? `Remove the route of ${route.hostname}` : undefined}
          onClick={onRemove}
        >
          Remove route
        </Button>
      </div>
    </div>
  );
}
