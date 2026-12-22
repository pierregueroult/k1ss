import { z } from "zod";

const DOMAIN = "Enter a domain such as example.com";
const HOSTNAME = "Enter a hostname such as app.example.com";
const PATH = "Enter a path such as /api";
const LABEL = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
const PATH_CHARACTERS = /^[A-Za-z0-9._~/-]*$/;

/** Lowercases ASCII letters only, like the controller. */
function asciiLowercase(value: string) {
  return value.replace(/[A-Z]/g, (letter) => letter.toLowerCase());
}

/**
 * The controller's domain rule: lowercase labels `[a-z0-9-]` of 1 to 63
 * characters without a hyphen at either end, at most 253 characters, at least
 * two labels, and not an IP address.
 */
function isValidName(name: string) {
  const labels = name.split(".");
  return (
    name.length <= 253 &&
    labels.length > 1 &&
    labels.every((label) => LABEL.test(label)) &&
    !/^\d+$/.test(labels.at(-1) ?? "")
  );
}

/** The controller's path rule; `isValidPath` takes the path before `normalizePath`. */
function isValidPath(path: string) {
  if (path === "" || path === "/") return true;
  const trimmed = path.endsWith("/") ? path.slice(0, -1) : path;
  return (
    trimmed.startsWith("/") &&
    path.length <= 256 &&
    PATH_CHARACTERS.test(trimmed) &&
    !trimmed
      .split("/")
      .slice(1)
      .some((segment) => segment === "" || segment === "." || segment === "..")
  );
}

function normalizePath(path: string) {
  if (path === "" || path === "/") return "/";
  return path.endsWith("/") ? path.slice(0, -1) : path;
}

const nameSchema = (message: string) =>
  z.string().trim().overwrite(asciiLowercase).refine(isValidName, message);

export const hostnameSchema = nameSchema(HOSTNAME);
export const pathSchema = z.string().trim().refine(isValidPath, PATH).transform(normalizePath);

export const domainInputSchema = z.object({
  name: nameSchema(DOMAIN),
  clusterId: z.uuid({ error: "Select a cluster." }),
});

export type DomainInput = z.output<typeof domainInputSchema>;

/** The full hostname of a route under `domain`; empty while no subdomain is typed. */
export function hostnameFrom(subdomain: string, domain: string) {
  const prefix = asciiLowercase(subdomain.trim());
  return prefix ? `${prefix}.${domain}` : "";
}

/** The API's message when `subdomain` does not make a valid hostname under `domain`. */
export function subdomainError(subdomain: string, domain: string) {
  return hostnameSchema.safeParse(hostnameFrom(subdomain, domain)).success ? undefined : HOSTNAME;
}

/**
 * Splits `hostname` on the most specific of `domains` that holds it, as the
 * controller does; a hostname outside every domain is a custom name.
 */
export function splitHostname(hostname: string, domains: string[]) {
  const domain = domains
    .filter((name) => hostname.length > name.length + 1 && hostname.endsWith(`.${name}`))
    .reduce<string | null>(
      (best, name) => (best && best.length >= name.length ? best : name),
      null,
    );
  return domain
    ? { domain, subdomain: hostname.slice(0, -domain.length - 1) }
    : { domain: null, subdomain: hostname };
}

export const domainStatusSchema = z.enum(["pending", "verified", "error"]);

export type DomainStatus = z.output<typeof domainStatusSchema>;

/** Only A records: the public entries answer on their IPv4 address. */
export const dnsRecordSchema = z.object({
  name: z.string(),
  kind: z.enum(["A"]),
  value: z.string(),
  optional: z.boolean(),
});

export type DnsRecord = z.output<typeof dnsRecordSchema>;

export const domainSchema = z.object({
  id: z.uuid(),
  name: z.string(),
  clusterId: z.uuid(),
  status: domainStatusSchema,
  message: z.string().nullable(),
  checkedAt: z.iso.datetime({ offset: true }).nullable(),
  createdAt: z.iso.datetime({ offset: true }),
  instructions: z.array(dnsRecordSchema),
});

export type Domain = z.output<typeof domainSchema>;

export const domainStatusLabels: Record<DomainStatus, string> = {
  pending: "Pending",
  verified: "Verified",
  error: "Error",
};
