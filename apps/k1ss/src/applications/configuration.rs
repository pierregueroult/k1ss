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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) postgres: Option<super::postgres::Postgres>,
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
    pub(super) variables: Vec<Variable>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) secret_bindings: Vec<super::secrets::Binding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) routes: Vec<super::routes::Route>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Variable {
    pub(super) component_id: Uuid,
    pub(super) name: String,
    pub(super) value: String,
    #[serde(default)]
    pub(super) build: bool,
    #[serde(default = "enabled")]
    pub(super) runtime: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BuildInput {
    pub(crate) name: String,
    pub(crate) kind: InputKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InputKind {
    Plain(String),
    Secret {
        id: Uuid,
        version: i32,
        mode: super::secrets::BuildMode,
    },
    /// The connection URL of a PostgreSQL database, built with the password
    /// of secret `id` just before the build and always passed as a BuildKit
    /// secret.
    DatabaseUrl {
        id: Uuid,
        version: i32,
        user: String,
        host: String,
        database: String,
    },
}

fn enabled() -> bool {
    true
}

impl Component {
    pub(super) fn name(&self) -> &str {
        &self.name
    }
}

impl Environment {
    pub(super) fn runtime_bindings(&self) -> impl Iterator<Item = &super::secrets::Binding> {
        self.secret_bindings
            .iter()
            .filter(|binding| binding.runtime)
    }

    pub(super) fn runtime_variables(&self) -> impl Iterator<Item = &Variable> {
        self.variables.iter().filter(|variable| variable.runtime)
    }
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
        let sources = self
            .components
            .iter()
            .filter(|component| component.git.is_some())
            .map(|component| component.id)
            .collect::<HashSet<_>>();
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
            super::secrets::validate_bindings(&environment.secret_bindings, &components, &sources)?;
            validate_variables(environment, &components, &sources)?;
            super::routes::validate(environment, &self.network)?;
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
        super::routes::validate_hostnames(&self.environments)?;
        super::postgres::validate(self)?;
        super::connection_variables::validate(self)?;
        super::connection_variables::normalize(self);
        self.validate_volumes()
    }
}

fn validate_variables(
    environment: &Environment,
    components: &HashSet<Uuid>,
    sources: &HashSet<Uuid>,
) -> Result<(), Error> {
    if environment.variables.len() > 128 {
        return Err(Error::Invalid(
            "An environment can define at most 128 variables",
        ));
    }
    let mut names = environment
        .secret_bindings
        .iter()
        .map(|binding| (binding.component_id, binding.variable.as_str()))
        .collect::<HashSet<_>>();
    for variable in &environment.variables {
        if !components.contains(&variable.component_id)
            || !super::secrets::valid_variable(&variable.name)
            || !names.insert((variable.component_id, variable.name.as_str()))
        {
            return Err(Error::Invalid(
                "Each variable needs a component and a unique environment variable name",
            ));
        }
        if variable.value.len() > 4096 || variable.value.contains('\0') {
            return Err(Error::Invalid(
                "A variable value must contain at most 4096 bytes and no NUL",
            ));
        }
        super::secrets::validate_usage(
            variable.build,
            variable.runtime,
            variable.component_id,
            sources,
        )?;
    }
    Ok(())
}

/// Lists the build-time variables and secrets of a component in one environment,
/// sorted by name. `versions` maps each secret ID to its current version; a
/// missing secret gets version 0, which no stored secret has, so the build fails
/// when it loads the material instead of silently dropping the input.
pub(super) fn build_inputs(
    config: &Configuration,
    environment: Uuid,
    component: Uuid,
    versions: &BTreeMap<Uuid, i32>,
) -> Vec<BuildInput> {
    let Some(environment) = config
        .environments
        .iter()
        .find(|item| item.id == environment)
    else {
        return Vec::new();
    };
    let variables = environment
        .variables
        .iter()
        .filter(|variable| variable.build && variable.component_id == component)
        .map(|variable| BuildInput {
            name: variable.name.clone(),
            kind: InputKind::Plain(variable.value.clone()),
        });
    let secrets = environment
        .secret_bindings
        .iter()
        .filter(|binding| binding.build && binding.component_id == component)
        .map(|binding| BuildInput {
            name: binding.variable.clone(),
            kind: InputKind::Secret {
                id: binding.secret_id,
                version: versions.get(&binding.secret_id).copied().unwrap_or(0),
                mode: binding.build_mode,
            },
        });
    let mut inputs = variables
        .chain(secrets)
        .chain(super::connection_variables::build_inputs(
            config, component, versions,
        ))
        .collect::<Vec<_>>();
    inputs.sort_by(|left, right| left.name.cmp(&right.name));
    inputs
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
    let default = format!("k1ss-{}", environment.id.simple());
    if environment.namespace.is_empty() {
        environment.namespace.clone_from(&default);
    }
    // `k1ss-system` holds the builder and `k1ss-<id>` the default namespace of
    // each environment: only an environment's own default may use the prefix.
    if environment.namespace.starts_with("k1ss-") && environment.namespace != default {
        return Err(Error::Invalid(
            "Namespaces starting with k1ss- are reserved for k1ss",
        ));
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

#[cfg(test)]
mod tests {
    use super::*;

    const ENVIRONMENT: &str = "3f1c7a52-8d4e-4b6a-9c21-5e7f0a1b2c3d";

    const PRE_LOT2_SNAPSHOT: &str = include_str!("testdata/pre-lot2-snapshot.json");
    const PRE_LOT2_EFFECTIVE: &str = include_str!("testdata/pre-lot2-effective.json");

    #[test]
    fn pre_lot2_snapshot_keeps_its_bytes_and_deployment_identity() -> anyhow::Result<()> {
        let config: Configuration = serde_json::from_str(PRE_LOT2_SNAPSHOT)?;
        assert_eq!(
            serde_json::to_string(&config)?,
            PRE_LOT2_SNAPSHOT.trim_end()
        );
        let effective =
            super::super::deployment::reconciliation::effective(&config, ENVIRONMENT.parse()?);
        assert_eq!(
            serde_json::to_string(&effective)?,
            PRE_LOT2_EFFECTIVE.trim_end()
        );
        Ok(())
    }

    const PRE_LOT3_SNAPSHOT: &str = include_str!("testdata/pre-lot3-snapshot.json");
    const PRE_LOT3_EFFECTIVE: &str = include_str!("testdata/pre-lot3-effective.json");

    /// A snapshot saved before public routes existed, with every field of the
    /// time, keeps its bytes and its deployment identity, so that it triggers
    /// no redeployment.
    #[test]
    fn pre_lot3_snapshot_keeps_its_bytes_and_deployment_identity() -> anyhow::Result<()> {
        let config: Configuration = serde_json::from_str(PRE_LOT3_SNAPSHOT)?;
        assert!(config.environments[0].routes.is_empty());
        let serialized = serde_json::to_string(&config)?;
        assert_eq!(serialized, PRE_LOT3_SNAPSHOT.trim_end());
        assert!(!serialized.contains("\"routes\""));
        let effective =
            super::super::deployment::reconciliation::effective(&config, ENVIRONMENT.parse()?);
        assert_eq!(
            serde_json::to_string(&effective)?,
            PRE_LOT3_EFFECTIVE.trim_end()
        );
        Ok(())
    }

    const PRE_LOT4_SNAPSHOT: &str = include_str!("testdata/pre-lot4-snapshot.json");
    const PRE_LOT4_EFFECTIVE: &str = include_str!("testdata/pre-lot4-effective.json");

    /// A snapshot saved before PostgreSQL components existed, with routes,
    /// variables, bindings, endpoints and a volume, keeps its bytes and its
    /// deployment identity.
    #[test]
    fn pre_lot4_snapshot_keeps_its_bytes_and_deployment_identity() -> anyhow::Result<()> {
        let config: Configuration = serde_json::from_str(PRE_LOT4_SNAPSHOT)?;
        assert!(config.components.iter().all(|item| item.postgres.is_none()));
        let serialized = serde_json::to_string(&config)?;
        assert_eq!(serialized, PRE_LOT4_SNAPSHOT.trim_end());
        assert!(!serialized.contains("\"postgres\""));
        // Saved again, it keeps its bytes: the normalisation of connection
        // variables leaves a connection without overrides as it is.
        let mut saved_again: Configuration = serde_json::from_str(PRE_LOT4_SNAPSHOT)?;
        saved_again.validate()?;
        assert_eq!(serde_json::to_string(&saved_again)?, serialized);
        let effective =
            super::super::deployment::reconciliation::effective(&config, ENVIRONMENT.parse()?);
        assert_eq!(
            serde_json::to_string(&effective)?,
            PRE_LOT4_EFFECTIVE.trim_end()
        );
        Ok(())
    }

    const WEB: &str = "6a0e5d1c-2b3f-4c8d-9e7a-1f2b3c4d5e6f";
    const API: &str = "7b1f6e2d-3c4a-4d9e-8f0b-2a3b4c5d6e7f";
    const SECRET: &str = "8c2a7f3e-4d5b-4e0f-9a1c-3b4c5d6e7f80";

    fn configuration(
        variables: serde_json::Value,
        bindings: serde_json::Value,
    ) -> anyhow::Result<Configuration> {
        Ok(serde_json::from_value(serde_json::json!({
            "name":"Auberge de Marnegrise","description":"",
            "components":[
                {"id":WEB,"name":"web","kind":"service","image":"docker.io/library/nginx:1.27","replicas":1},
                {"id":API,"name":"api","kind":"service","image":null,"replicas":1,
                 "git":{"repository":"marnegrise","branch":"main","context":".","dockerfile":"Dockerfile"}}
            ],
            "environments":[{
                "id":ENVIRONMENT,"name":"Production","clusterId":"1e2d3c4b-5a69-4788-9a0b-c1d2e3f4a5b6",
                "namespace":"marnegrise","overrides":{},"variables":variables,"secretBindings":bindings
            }]
        }))?)
    }

    fn variable(
        component: &str,
        name: &str,
        value: &str,
        build: bool,
        runtime: bool,
    ) -> serde_json::Value {
        serde_json::json!({"componentId":component,"name":name,"value":value,"build":build,"runtime":runtime})
    }

    fn rejected(config: anyhow::Result<Configuration>) -> anyhow::Result<bool> {
        Ok(matches!(config?.validate(), Err(Error::Invalid(_))))
    }

    #[test]
    fn controller_namespaces_are_reserved() -> anyhow::Result<()> {
        let own = format!("k1ss-{}", Uuid::parse_str(ENVIRONMENT)?.simple());
        let other = format!("k1ss-{}", Uuid::new_v4().simple());
        for namespace in ["k1ss-system", "k1ss-apps", other.as_str()] {
            let mut config = configuration(serde_json::json!([]), serde_json::json!([]))?;
            config.environments[0].namespace = namespace.to_owned();
            assert!(
                matches!(
                    config.validate(),
                    Err(Error::Invalid(message)) if message.contains("k1ss-")
                ),
                "{namespace}"
            );
        }
        for namespace in ["", own.as_str(), "k1ss", "marnegrise-k1ss-web"] {
            let mut config = configuration(serde_json::json!([]), serde_json::json!([]))?;
            config.environments[0].namespace = namespace.to_owned();
            config.validate()?;
            if namespace.is_empty() {
                assert_eq!(config.environments[0].namespace, own);
            }
        }
        Ok(())
    }

    #[test]
    fn pre_lot2_snapshot_loads_with_runtime_only_bindings() -> anyhow::Result<()> {
        let config: Configuration = serde_json::from_str(PRE_LOT2_SNAPSHOT)?;
        let environment = &config.environments[0];
        assert!(environment.variables.is_empty());
        assert_eq!(environment.secret_bindings.len(), 2);
        for binding in &environment.secret_bindings {
            assert!(binding.runtime && !binding.build);
            assert!(binding.build_mode == super::super::secrets::BuildMode::Secret);
        }
        let serialized = serde_json::to_string(&config)?;
        assert_eq!(serialized, PRE_LOT2_SNAPSHOT.trim_end());
        for field in ["variables", "build", "runtime", "buildMode"] {
            assert!(!serialized.contains(&format!("\"{field}\"")));
        }
        Ok(())
    }

    #[test]
    fn variables_and_build_flags_round_trip_in_camel_case() -> anyhow::Result<()> {
        let mut config = configuration(
            serde_json::json!([variable(API, "MODE", "production", true, true)]),
            serde_json::json!([{"componentId":API,"variable":"NPM_TOKEN","secretId":SECRET,
                "build":true,"runtime":false,"buildMode":"argument"}]),
        )?;
        config.validate()?;
        let value = serde_json::to_value(&config)?;
        let environment = &value["environments"][0];
        assert_eq!(
            environment["variables"][0],
            variable(API, "MODE", "production", true, true)
        );
        assert_eq!(environment["secretBindings"][0]["buildMode"], "argument");
        assert_eq!(environment["secretBindings"][0]["runtime"], false);
        let reloaded: Configuration = serde_json::from_value(value)?;
        assert!(reloaded == config);
        Ok(())
    }

    #[test]
    fn variable_needs_build_or_runtime() -> anyhow::Result<()> {
        assert!(rejected(configuration(
            serde_json::json!([variable(API, "MODE", "x", false, false)]),
            serde_json::json!([]),
        ))?);
        assert!(rejected(configuration(
            serde_json::json!([]),
            serde_json::json!([{"componentId":API,"variable":"TOKEN","secretId":SECRET,"runtime":false}]),
        ))?);
        Ok(())
    }

    #[test]
    fn build_variable_needs_git_source() -> anyhow::Result<()> {
        let mut config = configuration(
            serde_json::json!([variable(WEB, "MODE", "x", true, true)]),
            serde_json::json!([]),
        )?;
        assert!(matches!(
            config.validate(),
            Err(Error::Invalid("Build variables need a Git source"))
        ));
        let mut config = configuration(
            serde_json::json!([]),
            serde_json::json!([{"componentId":WEB,"variable":"TOKEN","secretId":SECRET,"build":true}]),
        )?;
        assert!(matches!(
            config.validate(),
            Err(Error::Invalid("Build variables need a Git source"))
        ));
        configuration(
            serde_json::json!([variable(API, "MODE", "x", true, false)]),
            serde_json::json!([]),
        )?
        .validate()?;
        Ok(())
    }

    #[test]
    fn argument_mode_needs_build() -> anyhow::Result<()> {
        assert!(rejected(configuration(
            serde_json::json!([]),
            serde_json::json!([{"componentId":API,"variable":"TOKEN","secretId":SECRET,"buildMode":"argument"}]),
        ))?);
        Ok(())
    }

    #[test]
    fn duplicate_name_across_variables_and_bindings_is_rejected() -> anyhow::Result<()> {
        assert!(rejected(configuration(
            serde_json::json!([variable(API, "TOKEN", "x", false, true)]),
            serde_json::json!([{"componentId":API,"variable":"TOKEN","secretId":SECRET}]),
        ))?);
        assert!(rejected(configuration(
            serde_json::json!([
                variable(API, "MODE", "x", false, true),
                variable(API, "MODE", "y", true, false)
            ]),
            serde_json::json!([]),
        ))?);
        configuration(
            serde_json::json!([variable(WEB, "TOKEN", "x", false, true)]),
            serde_json::json!([{"componentId":API,"variable":"TOKEN","secretId":SECRET}]),
        )?
        .validate()?;
        Ok(())
    }

    #[test]
    fn variable_value_over_4096_bytes_is_rejected() -> anyhow::Result<()> {
        configuration(
            serde_json::json!([variable(API, "MODE", &"a".repeat(4096), false, true)]),
            serde_json::json!([]),
        )?
        .validate()?;
        assert!(rejected(configuration(
            serde_json::json!([variable(API, "MODE", &"a".repeat(4097), false, true)]),
            serde_json::json!([]),
        ))?);
        assert!(rejected(configuration(
            serde_json::json!([variable(API, "MODE", "a\0b", false, true)]),
            serde_json::json!([]),
        ))?);
        assert!(rejected(configuration(
            serde_json::json!([variable(API, "1MODE", "x", false, true)]),
            serde_json::json!([]),
        ))?);
        Ok(())
    }

    #[test]
    fn more_than_128_variables_is_rejected() -> anyhow::Result<()> {
        let variables = |count: usize| {
            serde_json::Value::Array(
                (0..count)
                    .map(|index| variable(API, &format!("VARIABLE_{index}"), "x", false, true))
                    .collect(),
            )
        };
        configuration(variables(128), serde_json::json!([]))?.validate()?;
        assert!(rejected(configuration(
            variables(129),
            serde_json::json!([])
        ))?);
        Ok(())
    }

    #[test]
    fn more_than_64_secret_bindings_is_rejected() -> anyhow::Result<()> {
        let bindings = |count: usize| {
            serde_json::Value::Array(
                (0..count)
                    .map(|index| {
                        serde_json::json!({"componentId":API,"variable":format!("SECRET_{index}"),"secretId":SECRET})
                    })
                    .collect(),
            )
        };
        configuration(serde_json::json!([]), bindings(64))?.validate()?;
        assert!(rejected(configuration(
            serde_json::json!([]),
            bindings(65)
        ))?);
        Ok(())
    }

    #[test]
    fn build_inputs_change_only_with_build_values() -> anyhow::Result<()> {
        let build_config = |mode: &str, greeting: &str| {
            configuration(
                serde_json::json!([
                    variable(API, "MODE", mode, false, true),
                    variable(API, "GREETING", greeting, true, false),
                    variable(WEB, "OTHER", "x", false, true)
                ]),
                serde_json::json!([
                    {"componentId":API,"variable":"NPM_TOKEN","secretId":SECRET,"build":true,"runtime":false},
                    {"componentId":API,"variable":"DATABASE_URL","secretId":"9d3b8a4f-5e6c-4f1a-8b2d-4c5d6e7f8091"}
                ]),
            )
        };
        let environment: Uuid = ENVIRONMENT.parse()?;
        let api: Uuid = API.parse()?;
        let secret: Uuid = SECRET.parse()?;
        let versions = BTreeMap::from([(secret, 2)]);
        let base = build_inputs(
            &build_config("production", "hello")?,
            environment,
            api,
            &versions,
        );
        assert_eq!(
            base,
            vec![
                BuildInput {
                    name: "GREETING".into(),
                    kind: InputKind::Plain("hello".into())
                },
                BuildInput {
                    name: "NPM_TOKEN".into(),
                    kind: InputKind::Secret {
                        id: secret,
                        version: 2,
                        mode: super::super::secrets::BuildMode::Secret
                    }
                },
            ]
        );
        assert_eq!(
            build_inputs(
                &build_config("staging", "hello")?,
                environment,
                api,
                &versions
            ),
            base
        );
        assert_ne!(
            build_inputs(
                &build_config("production", "bonjour")?,
                environment,
                api,
                &versions
            ),
            base
        );
        assert_ne!(
            build_inputs(
                &build_config("production", "hello")?,
                environment,
                api,
                &BTreeMap::from([(secret, 3)])
            ),
            base
        );
        assert!(
            build_inputs(
                &build_config("production", "hello")?,
                environment,
                WEB.parse()?,
                &versions
            )
            .is_empty()
        );
        Ok(())
    }
}
