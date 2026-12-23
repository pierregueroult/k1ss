use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::Error;

#[derive(Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Network {
    pub(super) endpoints: Vec<Endpoint>,
    pub(super) connections: Vec<Connection>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Endpoint {
    pub(super) id: Uuid,
    pub(super) name: String,
    pub(super) component_id: Uuid,
    pub(super) port: u16,
    pub(super) protocol: Protocol,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Connection {
    pub(super) id: Uuid,
    pub(super) source_id: Uuid,
    pub(super) endpoint_id: Uuid,
    /// Overrides of the variables a connection to a PostgreSQL component
    /// injects into its source: a key left out keeps its default name, is
    /// enabled and is set at run time only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) variables: Vec<ConnectionVariable>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ConnectionVariable {
    pub(super) key: Key,
    pub(super) name: String,
    pub(super) enabled: bool,
    pub(super) build: bool,
}

/// A variable a connection to a PostgreSQL component injects.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub(super) enum Key {
    DatabaseUrl,
    Host,
    Port,
    User,
    Password,
    Database,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Protocol {
    Tcp,
    Udp,
}

impl Protocol {
    pub(super) fn kubernetes(self) -> &'static str {
        match self {
            Self::Tcp => "TCP",
            Self::Udp => "UDP",
        }
    }
}

impl Network {
    pub(super) fn is_empty(&self) -> bool {
        self.endpoints.is_empty() && self.connections.is_empty()
    }

    pub(super) fn validate(&mut self, components: &HashSet<Uuid>) -> Result<(), Error> {
        if self.endpoints.len() > 30 || self.connections.len() > 60 {
            return Err(Error::Invalid(
                "Application networking exceeds its size limits",
            ));
        }
        let mut endpoints = HashMap::new();
        for endpoint in &mut self.endpoints {
            super::configuration::validate_name(&mut endpoint.name)?;
            if endpoint.id.is_nil()
                || endpoint.port == 0
                || !components.contains(&endpoint.component_id)
            {
                return Err(Error::Invalid(
                    "An endpoint needs an ID, a component and a valid port",
                ));
            }
            if endpoints
                .insert(endpoint.id, endpoint.component_id)
                .is_some()
            {
                return Err(Error::Invalid("Endpoint IDs must be unique"));
            }
        }
        let mut ids = HashSet::new();
        let mut routes = HashSet::new();
        for connection in &self.connections {
            let Some(destination) = endpoints.get(&connection.endpoint_id) else {
                return Err(Error::Invalid("A connection references a missing endpoint"));
            };
            if connection.id.is_nil()
                || !ids.insert(connection.id)
                || !routes.insert((connection.source_id, connection.endpoint_id))
            {
                return Err(Error::Invalid(
                    "Connection IDs and source–endpoint pairs must be unique",
                ));
            }
            if !components.contains(&connection.source_id) || connection.source_id == *destination {
                return Err(Error::Invalid(
                    "A connection needs two distinct existing components",
                ));
            }
        }
        Ok(())
    }
}
