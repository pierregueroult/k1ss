# Fleet, WireGuard, and machine metrics

The database enforces a single fleet. Initialization creates the **Default** site. Each node belongs to a site, and that site determines its fleet. Move machines out of a site before deleting it. A node can have several roles, with uniqueness enforced for each node and role pair. Only the Gateway role can be assigned by hand, and a revoked node cannot receive it.

Use **Infrastructure → Fleet** to view machines, manage sites, set the public entry and application placement, and issue a one-time enrollment token. Pass the token on standard input to `k1ss agent join --controller <url> --name <name> --hostname <hostname>`. The controller URL normally uses HTTPS. The `--allow-http` mode is reserved for an isolated development network.

The Controller administers fleet state. Each machine has a local agent. Relay and Gateway describe distinct responsibilities and can coexist with Controller. The current lab validates controller–agent connectivity. The target topology prioritizes direct connections with automatic relay fallback. See [remaining network work](../roadmap/remaining-work.md).

k1ss manages WireGuard keys, peer configuration, private addressing, and the Linux `k1ss0` interface. Linux must provide WireGuard support. The integration uses the Linux interface directly and keeps credentials and peer state across restarts.

## Public addresses, entry, and placement

Each machine shows a **Public IP** column. k1ss observes the public IPv4 and IPv6 addresses from the WireGuard endpoints the machine connects from. Use the public address dialog to override either address. An override wins over the observed value, setting both replaces any previous overrides, and clearing a field returns to the observed address. Only public addresses are accepted.

The **Public entry** switch, in the **Network** menu of a node, assigns or removes the Gateway role on a machine. The **Accept applications** switch sets placement. With the default automatic placement, Controller and Gateway machines are kept for system services once the cluster has other workers (see [K3s cluster management](clusters.md)). Allowing applications lifts that reservation for the machine.

## Agent versions

The controller and every agent must run the same k1ss release. Each agent announces its k1ss version and architecture at the start of every connection to the controller, about every 5 seconds, and the **Version** column shows them. A machine that has not connected since it was enrolled, or runs a release that does not announce its version, shows _Unknown_.

When a machine's version differs from the controller's, in either direction, the column adds a _Controller runs `<version>`_ badge and the reason the machine has not moved to that version yet. _No release of `<version>` is available_ means the controller found no published release of its own version for the machine's architecture, as with a local build or the lab: the agent keeps working with its own version meanwhile. The reason is kept only while the controller runs the version it was found under: after the controller changes version, a machine shows the badge without a reason until it connects again, or is up to date if it already runs the new version. A revoked machine shows its last version without a badge. Until agents update themselves, upgrade the controller and all agents together.

Open **Operations → Observability** for Fleet Monitoring. Agents collect physical CPU, memory, disk, temperature, network, WireGuard, uptime, load, and system information. The controller persists samples for history and the dashboard renders charts. Sensor availability depends on the machine. Kubernetes workload consumption is shown separately.
