# Fleet, WireGuard, and machine metrics

The database enforces a single fleet. Initialization creates the **Default** site. Each node belongs to a site, and that site determines its fleet. Move machines out of a site before deleting it. A node can have several roles, with uniqueness enforced for each node and role pair.

Use **Infrastructure → Fleet** to view machines, manage sites, assign roles, and issue a one-time enrollment token. Pass the token on standard input to `k1ss agent join --controller <url> --name <name> --hostname <hostname>`. The controller URL normally uses HTTPS. The `--allow-http` mode is reserved for an isolated development network.

The Controller administers fleet state. Each machine has a local agent. Relay and Gateway describe distinct responsibilities and can coexist with Controller. The current lab validates controller–agent connectivity. The target topology prioritizes direct connections with automatic relay fallback. See [remaining network work](../roadmap/remaining-work.md).

k1ss manages WireGuard keys, peer configuration, private addressing, and the Linux `k1ss0` interface. Linux must provide WireGuard support. The integration uses the Linux interface directly and keeps credentials and peer state across restarts.

Open **Operations → Observability** for Fleet Monitoring. Agents collect physical CPU, memory, disk, temperature, network, WireGuard, uptime, load, and system information. The controller persists samples for history and the dashboard renders charts. Sensor availability depends on the machine. Kubernetes workload consumption is shown separately.
