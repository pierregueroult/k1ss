use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Error, networking::Network, volumes::Volume};

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Configuration {
    name: String,
    description: String,
    pub(super) components: Vec<Component>,
    pub(super) environments: Vec<Environment>,
    #[serde(default, skip_serializing_if = "Network::is_empty")]
    pub(super) network: Network,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) volumes: Vec<Volume>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Component {
    pub(super) id: Uuid,
    name: String,
    pub(super) kind: Kind,
    pub(super) image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) git: Option<super::git::Source>,
    pub(super) replicas: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cpu_millis: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) memory_mib: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) readiness: Option<Probe>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) enum Kind {
    Service,
    Stateful,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Environment {
    pub(super) id: Uuid,
    name: String,
    pub(super) cluster_id: Uuid,
    pub(super) namespace: String,
    pub(super) overrides: BTreeMap<Uuid, Override>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) secret_bindings: Vec<super::secrets::Binding>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Override {
    pub(super) image: Option<String>,
    pub(super) replicas: Option<u16>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Probe {
    pub(super) port: u16,
    pub(super) path: String,
}

impl Configuration {
    pub(super) fn validate(&mut self) -> Result<(), Error> {
        validate_name(&mut self.name)?;
        if self.description.len() > 2000
            || self.components.len() > 100
            || self.environments.len() > 30
        {
            return Err(Error::Invalid(
                "Application configuration exceeds its size limits",
            ));
        }
        let mut components = HashSet::new();
        for component in &mut self.components {
            validate_name(&mut component.name)?;
            if component.id.is_nil() || !components.insert(component.id) {
                return Err(Error::Invalid("Component IDs must be unique and non-empty"));
            }
            validate_image(component.image.as_deref())?;
            if let Some(source) = &component.git {
                source.validate()?;
            }
            if component.cpu_millis == Some(0) || component.memory_mib == Some(0) {
                return Err(Error::Invalid("CPU and memory must be positive"));
            }
            if component.readiness.as_ref().is_some_and(|probe| {
                probe.port == 0
                    || !probe.path.starts_with('/')
                    || probe.path.len() > 256
                    || !probe.path.bytes().all(|byte| byte.is_ascii_graphic())
            }) {
                return Err(Error::Invalid("Invalid HTTP readiness probe"));
            }
        }
        self.network.validate(&components)?;
        let mut environments = HashSet::new();
        for environment in &mut self.environments {
            validate_name(&mut environment.name)?;
            if environment.id.is_nil() || !environments.insert(environment.id) {
                return Err(Error::Invalid(
                    "Environment IDs must be unique and non-empty",
                ));
            }
            validate_namespace(environment)?;
            super::secrets::validate_bindings(&environment.secret_bindings, &components)?;
            for (&component, value) in &environment.overrides {
                if !components.contains(&component) {
                    return Err(Error::Invalid("An override references a missing component"));
                }
                validate_image(value.image.as_deref())?;
            }
            environment
                .overrides
                .retain(|_, value| value.image.is_some() || value.replicas.is_some());
        }
        self.validate_volumes()
    }
}

pub(super) fn validate_name(name: &mut String) -> Result<(), Error> {
    *name = name.trim().to_owned();
    if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "Names must contain 1 to 128 bytes and no control characters",
        ));
    }
    Ok(())
}

fn validate_image(value: Option<&str>) -> Result<(), Error> {
    if value.is_some_and(|image| {
        image.is_empty()
            || image.len() > 512
            || !image
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"./_:-@".contains(&byte))
    }) {
        return Err(Error::Invalid("Invalid OCI image reference"));
    }
    Ok(())
}

fn validate_namespace(environment: &mut Environment) -> Result<(), Error> {
    if environment.namespace.is_empty() {
        environment.namespace = format!("k1ss-{}", environment.id.simple());
    }
    let namespace = environment.namespace.as_bytes();
    if namespace.len() > 63
        || !namespace[0].is_ascii_lowercase() && !namespace[0].is_ascii_digit()
        || !namespace[namespace.len() - 1].is_ascii_lowercase()
            && !namespace[namespace.len() - 1].is_ascii_digit()
        || !namespace
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
        || environment.namespace == "default"
        || environment.namespace.starts_with("kube-")
    {
        return Err(Error::Invalid("Invalid or reserved Kubernetes namespace"));
    }
    Ok(())
}
