//! Public exposure of the applications: domains, route names and the DNS
//! checks that prove a name points at the cluster's public entries.

pub(crate) mod cert_manager;
pub(crate) mod checks;
pub(crate) mod controller_route;
pub(crate) mod dns;
pub(crate) mod domains;
pub(crate) mod names;
pub(crate) mod probe;
pub(crate) mod system;
pub(crate) mod traefik;

/// Router extension present when the lab setting `[exposure]
/// private_addresses` is on: private addresses are then accepted as public
/// machine addresses.
#[derive(Clone, Copy)]
pub(crate) struct PrivateAddresses;

/// Router extension holding the controller's own HTTPS domain, `[server.tls]
/// domain`, when one is configured: no domain or route may take it.
#[derive(Clone)]
pub(crate) struct ControllerDomain(pub(crate) String);
