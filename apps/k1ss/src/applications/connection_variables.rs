//! The variables a connection to a PostgreSQL component injects into its
//! source component: `PGHOST`, `PGPORT`, `PGUSER`, `PGDATABASE`, the
//! `PGPASSWORD` secret binding and `DATABASE_URL`. They are derived when the
//! plan or the build inputs are computed and never stored; the connection
//! only keeps its overrides (name, enabled, build).

use std::collections::{BTreeMap, HashMap, HashSet};

use uuid::Uuid;

use super::{
    BuildInput, Configuration, Error, InputKind,
    configuration::Variable,
    deployment::networking::endpoint_service,
    networking::{Connection, Key},
    postgres::{self, PORT, Postgres},
    secrets::{self, Binding, BuildMode},
};

/// Every key with its default name.
const DEFAULTS: [(Key, &str); 6] = [
    (Key::DatabaseUrl, "DATABASE_URL"),
    (Key::Host, "PGHOST"),
    (Key::Port, "PGPORT"),
    (Key::User, "PGUSER"),
    (Key::Password, "PGPASSWORD"),
    (Key::Database, "PGDATABASE"),
];
/// The order of the plain variables in the container environment: the URL
/// last, after the variables it could be read alongside.
const PLAIN: [Key; 5] = [
    Key::Host,
    Key::Port,
    Key::User,
    Key::Database,
    Key::DatabaseUrl,
];
const INVALID: &str =
    "Each connection variable needs a key used once and a valid environment variable name";

/// One variable of a connection once its override is applied.
struct Setting<'a> {
    key: Key,
    name: &'a str,
    enabled: bool,
    build: bool,
}

/// The six variables of `connection`, in the order of [`DEFAULTS`]: a key
/// without override keeps its default name, is enabled and is set at run
/// time only.
fn settings(connection: &Connection) -> [Setting<'_>; 6] {
    DEFAULTS.map(|(key, name)| {
        connection
            .variables
            .iter()
            .find(|variable| variable.key == key)
            .map_or(
                Setting {
                    key,
                    name,
                    enabled: true,
                    build: false,
                },
                |variable| Setting {
                    key,
                    name: &variable.name,
                    enabled: variable.enabled,
                    build: variable.enabled && variable.build,
                },
            )
    })
}

/// A connection to a saved database.
struct Link<'a> {
    source: Uuid,
    postgres: &'a Postgres,
    password: Uuid,
    host: String,
    settings: [Setting<'a>; 6],
}

impl Link<'_> {
    fn setting(&self, key: Key) -> &Setting<'_> {
        &self.settings[DEFAULTS
            .iter()
            .position(|(candidate, _)| *candidate == key)
            .unwrap_or_default()]
    }

    /// The run-time value of a variable. The password is a reference to its
    /// variable, which the URL embeds: Kubernetes expands it because the
    /// secret bindings come first in the container environment.
    fn value(&self, key: Key) -> String {
        match key {
            Key::Host => self.host.clone(),
            Key::Port => PORT.to_string(),
            Key::User => self.postgres.user.clone(),
            Key::Database => self.postgres.database.clone(),
            Key::Password => format!("$({})", self.setting(Key::Password).name),
            Key::DatabaseUrl => url(
                &self.postgres.user,
                &self.value(Key::Password),
                &self.host,
                &self.postgres.database,
            ),
        }
    }
}

/// Every connection of `configuration` to a database saved with its
/// password.
fn links(configuration: &Configuration) -> Vec<Link<'_>> {
    configuration
        .network
        .connections
        .iter()
        .filter_map(|connection| {
            let endpoint = configuration
                .network
                .endpoints
                .iter()
                .find(|endpoint| endpoint.id == connection.endpoint_id)?;
            let (postgres, password) = postgres::settings(configuration, endpoint.component_id)?;
            Some(Link {
                source: connection.source_id,
                postgres,
                password,
                host: endpoint_service(endpoint.id),
                settings: settings(connection),
            })
        })
        .collect()
}

/// The connection URL of a database. User and database names match
/// `^[a-z_][a-z0-9_]{0,62}$` and passwords only use unreserved characters,
/// so nothing needs percent-encoding.
pub(crate) fn url(user: &str, password: &str, host: &str, database: &str) -> String {
    format!("postgresql://{user}:{password}@{host}:{PORT}/{database}")
}

/// The password inside `url`, built by [`url`] with these other parts.
pub(crate) fn url_password<'a>(
    url: &'a str,
    user: &str,
    host: &str,
    database: &str,
) -> Option<&'a str> {
    url.strip_prefix(&format!("postgresql://{user}:"))?
        .strip_suffix(&format!("@{host}:{PORT}/{database}"))
}

/// Checks the connection variables of `configuration` at save time. A
/// database without password yet counts: its password is generated by the
/// same save.
pub(super) fn validate(configuration: &Configuration) -> Result<(), Error> {
    let databases = configuration
        .components
        .iter()
        .filter(|component| component.postgres.is_some())
        .map(|component| component.id)
        .collect::<HashSet<_>>();
    let sources = configuration
        .components
        .iter()
        .filter(|component| component.git.is_some())
        .map(|component| component.id)
        .collect::<HashSet<_>>();
    let endpoints = configuration
        .network
        .endpoints
        .iter()
        .map(|endpoint| (endpoint.id, endpoint.component_id))
        .collect::<HashMap<_, _>>();
    let mut injected = HashMap::<Uuid, HashSet<&str>>::new();
    for connection in &configuration.network.connections {
        let database = endpoints
            .get(&connection.endpoint_id)
            .is_some_and(|component| databases.contains(component));
        if !database {
            if connection.variables.is_empty() {
                continue;
            }
            return Err(Error::Invalid(
                "Connection variables need an endpoint of a PostgreSQL component",
            ));
        }
        let mut keys = HashSet::new();
        if connection
            .variables
            .iter()
            .any(|variable| !keys.insert(variable.key) || !secrets::valid_variable(&variable.name))
        {
            return Err(Error::Invalid(INVALID));
        }
        let settings = settings(connection);
        let enabled = |key: Key| {
            settings
                .iter()
                .any(|setting| setting.key == key && setting.enabled)
        };
        if enabled(Key::DatabaseUrl) && !enabled(Key::Password) {
            return Err(Error::Invalid(
                "DATABASE_URL needs the password variable of its connection",
            ));
        }
        let names = injected.entry(connection.source_id).or_default();
        for setting in settings.iter().filter(|setting| setting.enabled) {
            secrets::validate_usage(setting.build, true, connection.source_id, &sources)?;
            if !names.insert(setting.name)
                || defined(configuration, connection.source_id, setting.name)
            {
                return Err(Error::Defined {
                    name: setting.name.to_owned(),
                    component: configuration
                        .components
                        .iter()
                        .find(|component| component.id == connection.source_id)
                        .map(|component| component.name().to_owned())
                        .unwrap_or_default(),
                });
            }
        }
    }
    Ok(())
}

/// Drops the overrides equal to the default (default name, enabled, run time
/// only) and sorts the others in the order of [`DEFAULTS`], so that
/// equivalent overrides save the same configuration and keep its identity.
pub(super) fn normalize(configuration: &mut Configuration) {
    let rank = |key: Key| DEFAULTS.iter().position(|(candidate, _)| *candidate == key);
    for connection in &mut configuration.network.connections {
        connection.variables.retain(|variable| {
            !variable.enabled
                || variable.build
                || !DEFAULTS.contains(&(variable.key, variable.name.as_str()))
        });
        connection
            .variables
            .sort_by_key(|variable| rank(variable.key));
    }
}

/// Whether `component` already gets a variable called `name`: from an
/// environment, or from k1ss when it is a database itself.
fn defined(configuration: &Configuration, component: Uuid, name: &str) -> bool {
    let database = configuration
        .components
        .iter()
        .any(|item| item.id == component && item.postgres.is_some());
    database && postgres::DERIVED.contains(&name)
        || configuration.environments.iter().any(|environment| {
            environment
                .variables
                .iter()
                .any(|variable| variable.component_id == component && variable.name == name)
                || environment
                    .secret_bindings
                    .iter()
                    .any(|binding| binding.component_id == component && binding.variable == name)
        })
}

/// The run-time variables and password bindings of every connection to a
/// saved database, on its source component. They are the same in every
/// environment.
pub(super) fn derive(configuration: &Configuration) -> (Vec<Variable>, Vec<Binding>) {
    let mut variables = Vec::new();
    let mut bindings = Vec::new();
    for link in links(configuration) {
        for key in PLAIN {
            let setting = link.setting(key);
            if setting.enabled {
                variables.push(Variable {
                    component_id: link.source,
                    name: setting.name.to_owned(),
                    value: link.value(key),
                    build: setting.build,
                    runtime: true,
                });
            }
        }
        let password = link.setting(Key::Password);
        if password.enabled {
            bindings.push(Binding {
                component_id: link.source,
                variable: password.name.to_owned(),
                secret_id: link.password,
                build: password.build,
                runtime: true,
                build_mode: BuildMode::Secret,
            });
        }
    }
    (variables, bindings)
}

/// The build inputs of `component` from its connections to saved databases:
/// the password as a BuildKit secret, the URL as a BuildKit secret built
/// with the password just before the build, the others as build arguments.
/// A secret counts by its ID and version, at version 0 when it is missing.
pub(super) fn build_inputs(
    configuration: &Configuration,
    component: Uuid,
    versions: &BTreeMap<Uuid, i32>,
) -> Vec<BuildInput> {
    let mut inputs = Vec::new();
    for link in links(configuration) {
        if link.source != component {
            continue;
        }
        let version = versions.get(&link.password).copied().unwrap_or(0);
        for setting in link.settings.iter().filter(|setting| setting.build) {
            let kind = match setting.key {
                Key::Password => InputKind::Secret {
                    id: link.password,
                    version,
                    mode: BuildMode::Secret,
                },
                Key::DatabaseUrl => InputKind::DatabaseUrl {
                    id: link.password,
                    version,
                    user: link.postgres.user.clone(),
                    host: link.host.clone(),
                    database: link.postgres.database.clone(),
                },
                key => InputKind::Plain(link.value(key)),
            };
            inputs.push(BuildInput {
                name: setting.name.to_owned(),
                kind,
            });
        }
    }
    inputs
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, DbBackend, EntityTrait, QueryFilter, Statement};
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        applications::{InputKind, configuration, secrets::BuildMode},
        database::{self, entity::application_secret as secret},
        exposure::domains::tests::{insert_cluster, insert_node},
    };

    const DB: &str = "4d5e6f70-8192-4a3b-9c4d-5e6f708192a3";
    const API: &str = "5e6f7081-92a3-4b4c-8d5e-6f708192a3b4";
    const VOLUME: &str = "6f708192-a3b4-4c5d-9e6f-708192a3b4c5";
    const ENVIRONMENT: &str = "708192a3-b4c5-4d6e-8f70-8192a3b4c5d6";
    const ENDPOINT: &str = "8192a3b4-c5d6-4e7f-8091-a2b3c4d5e6f7";
    const CONNECTION: &str = "92a3b4c5-d6e7-4f80-91a2-b3c4d5e6f708";
    const SECRET: &str = "a3b4c5d6-e7f8-4091-a2b3-c4d5e6f70819";
    const HOST: &str = "endpoint-8192a3b4c5d64e7f8091a2b3c4d5e6f7";

    /// An application whose `api`, built from Git, connects to the endpoint
    /// `sql` of the PostgreSQL component `db`, with `secret` as its password
    /// when given.
    fn application(cluster: Uuid, secret: Option<&str>) -> Value {
        let mut postgres = json!({"version": 17, "database": "marnegrise", "user": "auberge"});
        if let Some(secret) = secret {
            postgres["passwordSecretId"] = json!(secret);
        }
        json!({
            "name": "Auberge de Marnegrise", "description": "",
            "components": [
                {"id": DB, "name": "db", "kind": "stateful", "image": null, "replicas": 1,
                 "postgres": postgres},
                {"id": API, "name": "api", "kind": "service", "image": null, "replicas": 1,
                 "git": {"repository": "marnegrise", "branch": "main", "context": "apps/api",
                    "dockerfile": "apps/api/Dockerfile"}}
            ],
            "environments": [{"id": ENVIRONMENT, "name": "Production", "clusterId": cluster,
                "namespace": "", "overrides": {}}],
            "network": {
                "endpoints": [{"id": ENDPOINT, "name": "sql", "componentId": DB, "port": 5432,
                    "protocol": "tcp"}],
                "connections": [{"id": CONNECTION, "sourceId": API, "endpointId": ENDPOINT}]
            },
            "volumes": [{"id": VOLUME, "name": "data", "sizeMib": 1024,
                "mount": {"componentId": DB, "path": "/var/lib/postgresql/data", "readOnly": false}}]
        })
    }

    fn saved(overrides: Value) -> anyhow::Result<Configuration> {
        let mut config = application(Uuid::new_v4(), Some(SECRET));
        config["network"]["connections"][0]["variables"] = overrides;
        let mut config: Configuration = serde_json::from_value(config)?;
        config.validate()?;
        Ok(config)
    }

    fn validated(config: Value) -> anyhow::Result<Result<(), String>> {
        let mut config: Configuration = serde_json::from_value(config)?;
        Ok(config.validate().map_err(|error| error.to_string()))
    }

    fn variables(config: &Configuration) -> Vec<(Uuid, String, String)> {
        derive(config)
            .0
            .into_iter()
            .map(|variable| {
                assert!(variable.runtime);
                (variable.component_id, variable.name, variable.value)
            })
            .collect()
    }

    fn bindings(config: &Configuration) -> Vec<(Uuid, String, Uuid)> {
        derive(config)
            .1
            .into_iter()
            .map(|binding| {
                assert!(binding.runtime);
                (binding.component_id, binding.variable, binding.secret_id)
            })
            .collect()
    }

    #[test]
    fn the_service_name_of_the_endpoint_is_the_host() -> anyhow::Result<()> {
        assert_eq!(
            super::super::deployment::networking::endpoint_service(ENDPOINT.parse()?),
            HOST
        );
        Ok(())
    }

    #[test]
    fn a_connection_to_a_database_derives_six_variables() -> anyhow::Result<()> {
        let config = saved(json!([]))?;
        let api: Uuid = API.parse()?;
        let owned = |name: &str, value: &str| (api, name.to_owned(), value.to_owned());
        assert_eq!(
            variables(&config),
            [
                owned("PGHOST", HOST),
                owned("PGPORT", "5432"),
                owned("PGUSER", "auberge"),
                owned("PGDATABASE", "marnegrise"),
                owned(
                    "DATABASE_URL",
                    &format!("postgresql://auberge:$(PGPASSWORD)@{HOST}:5432/marnegrise")
                ),
            ]
        );
        assert_eq!(
            bindings(&config),
            [(api, "PGPASSWORD".to_owned(), SECRET.parse()?)]
        );
        // An unsaved database, without password, derives nothing.
        let mut unsaved: Configuration = serde_json::from_value(application(Uuid::new_v4(), None))?;
        unsaved.validate()?;
        assert!(variables(&unsaved).is_empty());
        Ok(())
    }

    #[test]
    fn renamed_and_disabled_variables_follow_their_overrides() -> anyhow::Result<()> {
        let config = saved(json!([
            {"key": "password", "name": "DB_PASSWORD", "enabled": true, "build": false},
            {"key": "host", "name": "PGHOST", "enabled": false, "build": false},
            {"key": "databaseUrl", "name": "POSTGRES_URL", "enabled": true, "build": false}
        ]))?;
        let names = variables(&config)
            .into_iter()
            .map(|(_, name, value)| (name, value))
            .collect::<Vec<_>>();
        assert!(!names.iter().any(|(name, _)| name == "PGHOST"));
        assert_eq!(
            names.last(),
            Some(&(
                "POSTGRES_URL".to_owned(),
                format!("postgresql://auberge:$(DB_PASSWORD)@{HOST}:5432/marnegrise")
            ))
        );
        assert_eq!(names.len(), 4);
        assert_eq!(
            bindings(&config),
            [(API.parse()?, "DB_PASSWORD".to_owned(), SECRET.parse()?)]
        );
        Ok(())
    }

    #[test]
    fn renaming_a_variable_redeploys() -> anyhow::Result<()> {
        let effective = |overrides: Value| {
            Ok::<_, anyhow::Error>(super::super::deployment::reconciliation::effective(
                &saved(overrides)?,
                ENVIRONMENT.parse()?,
            ))
        };
        let renamed =
            json!([{"key": "password", "name": "DB_PASSWORD", "enabled": true, "build": false}]);
        assert_eq!(effective(json!([]))?, effective(json!([]))?);
        assert_eq!(effective(renamed.clone())?, effective(renamed.clone())?);
        assert_ne!(effective(json!([]))?, effective(renamed)?);
        Ok(())
    }

    #[test]
    fn equivalent_overrides_save_the_same_configuration() -> anyhow::Result<()> {
        let network = |overrides: Value| {
            Ok::<_, anyhow::Error>(serde_json::to_value(saved(overrides)?)?["network"].clone())
        };
        let renamed = json!({"key": "password", "name": "DB_PASSWORD", "enabled": true,
            "build": false});
        let url = json!({"key": "databaseUrl", "name": "POSTGRES_URL", "enabled": true,
            "build": false});
        let host = json!({"key": "host", "name": "PGHOST", "enabled": true, "build": false});
        // Entries equal to the default are dropped and the others follow the
        // order of the keys.
        let shuffled = network(json!([renamed.clone(), host.clone(), url.clone()]))?;
        assert_eq!(shuffled, network(json!([url.clone(), renamed.clone()]))?);
        assert_eq!(
            shuffled["connections"][0]["variables"],
            json!([url, renamed])
        );
        let defaults = network(json!([host]))?;
        assert_eq!(defaults, network(json!([]))?);
        assert!(defaults["connections"][0].get("variables").is_none());
        // A disabled default or a build flag is an override.
        for kept in [
            json!({"key": "host", "name": "PGHOST", "enabled": false, "build": false}),
            json!({"key": "host", "name": "PGHOST", "enabled": true, "build": true}),
        ] {
            assert_eq!(
                network(json!([kept.clone()]))?["connections"][0]["variables"],
                json!([kept])
            );
        }
        Ok(())
    }

    #[test]
    fn a_database_url_is_exactly_the_expected_string() {
        let value = url("auberge", "Ab3.x_~-", HOST, "marnegrise");
        assert_eq!(
            value,
            format!("postgresql://auberge:Ab3.x_~-@{HOST}:5432/marnegrise")
        );
        assert_eq!(
            url_password(&value, "auberge", HOST, "marnegrise"),
            Some("Ab3.x_~-")
        );
        assert_eq!(url_password(&value, "other", HOST, "marnegrise"), None);
    }

    /// A second database `archive` with its endpoint, connected from `api`
    /// with `overrides`.
    fn with_second_database(overrides: Value) -> Value {
        let mut config = application(Uuid::new_v4(), Some(SECRET));
        let (archive, endpoint) = (Uuid::new_v4(), Uuid::new_v4());
        if let Some(items) = config["components"].as_array_mut() {
            items.push(json!({"id": archive, "name": "archive", "kind": "stateful",
                "image": null, "replicas": 1, "postgres": {"version": 18,
                "database": "archive", "user": "archive", "passwordSecretId": SECRET}}));
        }
        if let Some(items) = config["volumes"].as_array_mut() {
            items.push(
                json!({"id": Uuid::new_v4(), "name": "archive", "sizeMib": 512, "mount":
                {"componentId": archive, "path": "/var/lib/postgresql/data", "readOnly": false}}),
            );
        }
        if let Some(items) = config["network"]["endpoints"].as_array_mut() {
            items.push(
                json!({"id": endpoint, "name": "archive", "componentId": archive,
                "port": 5432, "protocol": "tcp"}),
            );
        }
        if let Some(items) = config["network"]["connections"].as_array_mut() {
            items.push(
                json!({"id": Uuid::new_v4(), "sourceId": API, "endpointId": endpoint,
                "variables": overrides}),
            );
        }
        config
    }

    #[test]
    fn colliding_names_are_refused() -> anyhow::Result<()> {
        assert_eq!(
            validated(with_second_database(json!([])))?,
            Err("DATABASE_URL is already defined for api".to_owned())
        );
        let renamed = [
            "databaseUrl",
            "host",
            "port",
            "user",
            "password",
            "database",
        ]
        .into_iter()
        .map(|key| {
            json!({"key": key, "name": format!("ARCHIVE_{}", key.to_uppercase()),
                    "enabled": true, "build": false})
        })
        .collect::<Vec<_>>();
        assert_eq!(validated(with_second_database(json!(renamed)))?, Ok(()));

        let mut variable = application(Uuid::new_v4(), Some(SECRET));
        variable["environments"][0]["variables"] =
            json!([{"componentId": API, "name": "PGHOST", "value": "elsewhere"}]);
        assert_eq!(
            validated(variable)?,
            Err("PGHOST is already defined for api".to_owned())
        );
        let mut binding = application(Uuid::new_v4(), Some(SECRET));
        binding["environments"][0]["secretBindings"] =
            json!([{"componentId": API, "variable": "PGUSER", "secretId": SECRET}]);
        assert_eq!(
            validated(binding)?,
            Err("PGUSER is already defined for api".to_owned())
        );
        let mut twice = application(Uuid::new_v4(), Some(SECRET));
        twice["network"]["connections"][0]["variables"] = json!([
            {"key": "user", "name": "PGHOST", "enabled": true, "build": false}
        ]);
        assert_eq!(
            validated(twice)?,
            Err("PGHOST is already defined for api".to_owned())
        );
        // A variable of any environment counts.
        let mut second = application(Uuid::new_v4(), Some(SECRET));
        let cluster = second["environments"][0]["clusterId"].clone();
        if let Some(items) = second["environments"].as_array_mut() {
            items.push(
                json!({"id": Uuid::new_v4(), "name": "Staging", "clusterId": cluster,
                "namespace": "", "overrides": {},
                "variables": [{"componentId": API, "name": "PGPORT", "value": "6432"}]}),
            );
        }
        assert_eq!(
            validated(second)?,
            Err("PGPORT is already defined for api".to_owned())
        );
        // A disabled variable injects nothing, so it collides with nothing.
        let mut disabled = application(Uuid::new_v4(), Some(SECRET));
        disabled["network"]["connections"][0]["variables"] = json!([
            {"key": "host", "name": "PGHOST", "enabled": false, "build": false}
        ]);
        disabled["environments"][0]["variables"] =
            json!([{"componentId": API, "name": "PGHOST", "value": "elsewhere"}]);
        assert_eq!(validated(disabled)?, Ok(()));
        Ok(())
    }

    #[test]
    fn a_database_connected_to_another_keeps_its_own_variables() -> anyhow::Result<()> {
        // `archive` connects to `db` and renames PGUSER to one of its own
        // container variables.
        let mut config = with_second_database(json!([]));
        let archive = config["components"][2]["id"].clone();
        config["network"]["connections"][1] = json!({"id": Uuid::new_v4(), "sourceId": archive,
            "endpointId": ENDPOINT, "variables": [
                {"key": "user", "name": "POSTGRES_USER", "enabled": true, "build": false}]});
        assert_eq!(
            validated(config)?,
            Err("POSTGRES_USER is already defined for archive".to_owned())
        );
        Ok(())
    }

    #[test]
    fn invalid_overrides_are_refused() -> anyhow::Result<()> {
        type Case = (&'static str, Value, &'static str);
        let cases: [Case; 5] = [
            (
                "URL without password",
                json!([{"key": "password", "name": "PGPASSWORD", "enabled": false,
                    "build": false}]),
                "DATABASE_URL needs the password variable of its connection",
            ),
            (
                "key twice",
                json!([{"key": "host", "name": "A_HOST", "enabled": true, "build": false},
                    {"key": "host", "name": "B_HOST", "enabled": true, "build": false}]),
                "Each connection variable needs a key used once and a valid environment variable name",
            ),
            (
                "invalid name",
                json!([{"key": "host", "name": "PG-HOST", "enabled": true, "build": false}]),
                "Each connection variable needs a key used once and a valid environment variable name",
            ),
            (
                "unknown key",
                json!([{"key": "socket", "name": "PGSOCKET", "enabled": true, "build": false}]),
                "",
            ),
            (
                "build without Git",
                json!([{"key": "host", "name": "PGHOST", "enabled": true, "build": true}]),
                "Build variables need a Git source",
            ),
        ];
        for (case, overrides, message) in cases {
            let mut config = application(Uuid::new_v4(), Some(SECRET));
            config["network"]["connections"][0]["variables"] = overrides;
            if case == "build without Git" {
                config["components"][1]
                    .as_object_mut()
                    .map(|object| object.remove("git"));
                config["components"][1]["image"] = json!("docker.io/library/nginx:1.27");
            }
            if message.is_empty() {
                assert!(
                    serde_json::from_value::<Configuration>(config).is_err(),
                    "{case}"
                );
                continue;
            }
            assert_eq!(validated(config)?, Err(message.to_owned()), "{case}");
        }

        // Overrides on a connection to a component that is not a database.
        let mut config = application(Uuid::new_v4(), Some(SECRET));
        let web = Uuid::new_v4();
        if let Some(items) = config["components"].as_array_mut() {
            items.push(json!({"id": web, "name": "web", "kind": "service",
                "image": "docker.io/library/nginx:1.27", "replicas": 1}));
        }
        let endpoint = Uuid::new_v4();
        if let Some(items) = config["network"]["endpoints"].as_array_mut() {
            items.push(
                json!({"id": endpoint, "name": "http", "componentId": API, "port": 8080,
                "protocol": "tcp"}),
            );
        }
        if let Some(items) = config["network"]["connections"].as_array_mut() {
            items.push(json!({"id": Uuid::new_v4(), "sourceId": web, "endpointId": endpoint}));
        }
        assert_eq!(validated(config.clone())?, Ok(()));
        config["network"]["connections"][1]["variables"] =
            json!([{"key": "host", "name": "API_HOST", "enabled": true, "build": false}]);
        assert_eq!(
            validated(config)?,
            Err("Connection variables need an endpoint of a PostgreSQL component".to_owned())
        );
        Ok(())
    }

    fn built() -> Value {
        json!([
            {"key": "databaseUrl", "name": "DATABASE_URL", "enabled": true, "build": true},
            {"key": "password", "name": "PGPASSWORD", "enabled": true, "build": true},
            {"key": "host", "name": "PGHOST", "enabled": true, "build": true},
            {"key": "port", "name": "PGPORT", "enabled": false, "build": true}
        ])
    }

    #[test]
    fn build_inputs_name_the_secret_never_its_value() -> anyhow::Result<()> {
        let config = saved(built())?;
        let versions = BTreeMap::from([(SECRET.parse()?, 3)]);
        let inputs =
            configuration::build_inputs(&config, ENVIRONMENT.parse()?, API.parse()?, &versions);
        assert_eq!(
            inputs,
            [
                BuildInput {
                    name: "DATABASE_URL".into(),
                    kind: InputKind::DatabaseUrl {
                        id: SECRET.parse()?,
                        version: 3,
                        user: "auberge".into(),
                        host: HOST.into(),
                        database: "marnegrise".into(),
                    },
                },
                BuildInput {
                    name: "PGHOST".into(),
                    kind: InputKind::Plain(HOST.into()),
                },
                BuildInput {
                    name: "PGPASSWORD".into(),
                    kind: InputKind::Secret {
                        id: SECRET.parse()?,
                        version: 3,
                        mode: BuildMode::Secret,
                    },
                },
            ]
        );
        // Run-time only connections add no build input to the database.
        assert!(
            configuration::build_inputs(&config, ENVIRONMENT.parse()?, DB.parse()?, &versions)
                .is_empty()
        );
        let source: super::super::git::Source = serde_json::from_value(
            json!({"repository": "marnegrise", "branch": "main", "context": "apps/api",
                "dockerfile": "apps/api/Dockerfile"}),
        )?;
        let identity = |config: &Configuration, versions: &BTreeMap<Uuid, i32>| {
            let inputs =
                configuration::build_inputs(config, ENVIRONMENT.parse()?, API.parse()?, versions);
            Ok::<_, anyhow::Error>(super::super::git::identity(
                Uuid::nil(),
                &source,
                &"a".repeat(40),
                &inputs,
            )?)
        };
        let first = identity(&config, &versions)?;
        assert_eq!(first, identity(&saved(built())?, &versions)?);
        assert_ne!(first, identity(&saved(json!([]))?, &versions)?);
        assert_ne!(
            first,
            identity(&config, &BTreeMap::from([(SECRET.parse()?, 4)]))?
        );
        Ok(())
    }

    #[tokio::test]
    async fn the_password_reaches_the_build_only_as_a_buildkit_secret() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let vault = tempfile::tempdir()?;
        let db = database::open(&directory.path().join("k1ss.db")).await?;
        super::super::routes::tests::insert_author(&db).await?;
        let cluster = insert_cluster(&db).await?;
        let node = insert_node(&db, cluster, false, None, None).await?;
        // A K3s server on the controller, which secret injection requires.
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE cluster_nodes SET role = 'server' WHERE node_id = ?",
            [node.into()],
        ))
        .await?;
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO node_network (node_id, public_key, address_slot) VALUES (?, zeroblob(32), 1)",
            [node.into()],
        ))
        .await?;

        let app = Uuid::new_v4();
        let mut config = application(cluster, None);
        config["network"]["connections"][0]["variables"] = built();
        let transaction = database::begin_write(&db).await?;
        let revision = super::super::save_with_vault(
            &transaction,
            vault.path(),
            app,
            None,
            "author".to_owned(),
            serde_json::from_value(config)?,
            None,
        )
        .await?;
        transaction.commit().await?;
        let stored = secret::Entity::find()
            .filter(sea_orm::ColumnTrait::eq(
                &secret::Column::ApplicationId,
                app,
            ))
            .one(&db)
            .await?
            .expect("the generated password");
        let password = super::super::secrets::plain_value(vault.path(), &stored)?;
        let expected = format!("postgresql://auberge:{password}@{HOST}:5432/marnegrise");

        let saved: Configuration =
            serde_json::from_value(serde_json::to_value(&revision)?["configuration"].clone())?;
        let inputs = configuration::build_inputs(
            &saved,
            ENVIRONMENT.parse()?,
            API.parse()?,
            &BTreeMap::from([(stored.id, stored.version)]),
        );
        let values = super::super::secrets::build_values_in(
            &db,
            vault.path(),
            app,
            ENVIRONMENT.parse()?,
            inputs,
        )
        .await
        .map_err(anyhow::Error::msg)?;
        let value = |name: &str| {
            values
                .iter()
                .find(|(input, _)| input.name == name)
                .and_then(|(_, value)| value.clone())
        };
        assert_eq!(value("DATABASE_URL"), Some(expected.clone()));
        assert_eq!(value("PGPASSWORD"), Some(password.clone()));

        let request = crate::builds::buildctl::Request {
            endpoint: crate::builds::builder::Endpoint {
                address: std::net::Ipv4Addr::new(10, 77, 0, 3),
                port: 1234,
                server_name: "buildkitd.k1ss.internal".into(),
            },
            context_dir: "/work/source".into(),
            context: "apps/api".into(),
            dockerfile: "apps/api/Dockerfile".into(),
            image: "10.77.0.1:5000/k1ss/app/api:0123456789abcdef".into(),
            inputs: values,
        };
        let (arguments, environment) = crate::builds::buildctl::command(
            &request,
            &crate::builds::buildctl::Sources {
                context: "/work/source/apps/api".into(),
                dockerfile: "/work/source/apps/api/Dockerfile".into(),
            },
            &crate::builds::builder::ClientPaths {
                ca: "/data/build/ca.pem".into(),
                cert: "/data/build/client.pem".into(),
                key: "/data/build/client.key".into(),
                docker_config: "/data/build/docker".into(),
            },
            std::path::Path::new("/tmp/metadata.json"),
        );
        let arguments = arguments
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(
            arguments
                .iter()
                .all(|argument| !argument.contains(&password)),
            "{arguments:?}"
        );
        assert!(arguments.contains(&"id=DATABASE_URL,env=K1SS_BUILD_SECRET_0".to_owned()));
        assert!(arguments.contains(&"id=PGPASSWORD,env=K1SS_BUILD_SECRET_2".to_owned()));
        assert!(arguments.contains(&format!("build-arg:PGHOST={HOST}")));
        assert_eq!(
            arguments
                .iter()
                .filter(|argument| argument.starts_with("build-arg:"))
                .count(),
            1
        );
        assert!(environment.contains(&("K1SS_BUILD_SECRET_0".to_owned(), expected)));

        // The deployment binds the password and stores no value. An image
        // override stands for the finished build.
        let mut deployed = serde_json::to_value(&revision)?["configuration"].clone();
        deployed["environments"][0]["overrides"] =
            json!({API: {"image": "docker.io/library/nginx:1.27", "replicas": null}});
        let transaction = database::begin_write(&db).await?;
        super::super::save_with_vault(
            &transaction,
            vault.path(),
            app,
            Some(1),
            "author".to_owned(),
            serde_json::from_value(deployed)?,
            None,
        )
        .await?;
        super::super::deployment::enqueue(&transaction, app, ENVIRONMENT.parse()?, 2).await?;
        transaction.commit().await?;
        let plan = db
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT plan FROM application_deployment_operations",
            ))
            .await?
            .expect("a queued deployment")
            .try_get::<String>("", "plan")?;
        let plan: Value = serde_json::from_str(&plan)?;
        assert_eq!(
            plan["bindings"],
            json!([
                {"component": DB, "variable": "POSTGRES_PASSWORD", "secret": stored.id,
                    "version": 1},
                {"component": API, "variable": "PGPASSWORD", "secret": stored.id, "version": 1}
            ])
        );
        let api = plan["variables"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|variable| variable["component"] == API)
            .map(|variable| variable["name"].as_str().unwrap_or_default())
            .collect::<Vec<_>>();
        assert_eq!(
            api,
            ["PGHOST", "PGUSER", "PGDATABASE", "DATABASE_URL"],
            "PGPORT is disabled"
        );

        // No stored row holds the password in clear.
        let tables = db
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT name FROM sqlite_master WHERE type = 'table'",
            ))
            .await?;
        let mut checked = 0;
        for table in tables {
            let name = table.try_get::<String>("", "name")?;
            let columns = db
                .query_all_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT name FROM pragma_table_info(?)",
                    [name.clone().into()],
                ))
                .await?
                .into_iter()
                .map(|column| column.try_get::<String>("", "name"))
                .collect::<Result<Vec<_>, _>>()?;
            let text = columns
                .iter()
                .map(|column| format!("coalesce(CAST(\"{column}\" AS TEXT), '')"))
                .collect::<Vec<_>>()
                .join(" || ' ' || ");
            for row in db
                .query_all_raw(Statement::from_string(
                    DbBackend::Sqlite,
                    format!("SELECT CAST({text} AS BLOB) AS row FROM \"{name}\""),
                ))
                .await?
            {
                let bytes = row.try_get::<Vec<u8>>("", "row")?;
                assert!(
                    !bytes
                        .windows(password.len())
                        .any(|window| window == password.as_bytes()),
                    "{name}"
                );
                // The same search finds what the rows do hold.
                if bytes
                    .windows(16)
                    .any(|window| window == b"DATABASE_URL\",\"e")
                {
                    checked += 1;
                }
            }
        }
        assert!(checked > 0);
        Ok(())
    }
}
