//! Public exposure of the applications: domains, route names and the DNS
//! checks that prove a name points at the cluster's public entries.

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the domain checks call the resolver")
)]
pub(crate) mod dns;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the domain and route handlers validate names")
)]
pub(crate) mod names;

/// Router extension present when the lab setting `[exposure]
/// private_addresses` is on: private addresses are then accepted as public
/// machine addresses.
#[derive(Clone, Copy)]
pub(crate) struct PrivateAddresses;
