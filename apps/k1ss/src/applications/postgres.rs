//! PostgreSQL database components: a Stateful component whose `postgres`
//! block tells the controller what to derive at plan time (image, container
//! variables, password binding) and how to render it. The derived values are
//! never stored in the configuration.

use std::{collections::HashSet, path::Path};

use sea_orm::{ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    Configuration, Error,
    configuration::{Component, Kind},
    networking::Protocol,
    secrets::{self, Binding},
};
use crate::database::entity::{application_revision as revision, application_secret as secret};

/// The PostgreSQL port, the one the endpoint of a database must use.
pub(crate) const PORT: u16 = 5432;
/// Where the data volume of a database is mounted.
pub(crate) const DATA_PATH: &str = "/var/lib/postgresql/data";
/// The data directory, a subdirectory of the volume so that `initdb` finds
/// it empty even when the volume root holds `lost+found`.
pub(crate) const PGDATA: &str = "/var/lib/postgresql/data/pgdata";
/// The user and group of the `postgres` account in the official Debian
/// images.
pub(crate) const UID: u32 = 999;
const VERSIONS: std::ops::RangeInclusive<u8> = 15..=19;
/// The variables the controller sets on a database container.
const DERIVED: [&str; 4] = [
    "POSTGRES_PASSWORD",
    "POSTGRES_USER",
    "POSTGRES_DB",
    "PGDATA",
];
const FROZEN: &str = "The PostgreSQL settings of an existing database cannot change";
pub(crate) const IN_USE: &str = "This password belongs to a PostgreSQL database";
const PASSWORD_LENGTH: usize = 32;
const ALPHABET: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// The PostgreSQL settings of a component, frozen once saved.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Postgres {
    pub(crate) version: u8,
    pub(crate) database: String,
    pub(crate) user: String,
    /// The application secret holding the password: filled in by the save
    /// when absent on a new database.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) password_secret_id: Option<Uuid>,
}

/// What the rendering of a PostgreSQL workload needs, recorded in the plan.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct PostgresRuntime {
    pub(crate) version: u8,
    pub(crate) database: String,
    pub(crate) user: String,
}

impl Postgres {
    /// The official image of the major version, from Docker Hub.
    pub(crate) fn image(&self) -> String {
        format!("postgres:{}", self.version)
    }

    pub(crate) fn runtime(&self) -> PostgresRuntime {
        PostgresRuntime {
            version: self.version,
            database: self.database.clone(),
            user: self.user.clone(),
        }
    }
}

/// The PostgreSQL settings of `component` and the ID of its password secret,
/// when it is a saved database.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the connection variables of connected components use it"
    )
)]
pub(crate) fn settings(
    configuration: &Configuration,
    component: Uuid,
) -> Option<(&Postgres, Uuid)> {
    configuration
        .components
        .iter()
        .find(|item| item.id == component)
        .and_then(|item| item.postgres.as_ref())
        .and_then(|postgres| Some((postgres, postgres.password_secret_id?)))
}

pub(super) fn validate(configuration: &Configuration) -> Result<(), Error> {
    for component in &configuration.components {
        let Some(postgres) = &component.postgres else {
            continue;
        };
        if !VERSIONS.contains(&postgres.version) {
            return Err(Error::Invalid("PostgreSQL versions 15 to 19 are supported"));
        }
        if !valid_identifier(&postgres.database) || !valid_identifier(&postgres.user) {
            return Err(Error::Invalid(
                "A PostgreSQL database or user name has 1 to 63 lowercase letters, digits or _ and does not start with a digit",
            ));
        }
        if postgres.password_secret_id.is_some_and(|id| id.is_nil()) {
            return Err(Error::Invalid("Invalid PostgreSQL password secret"));
        }
        if component.kind != Kind::Stateful
            || component.image.is_some()
            || component.git.is_some()
            || component.readiness.is_some()
        {
            return Err(Error::Invalid(
                "A PostgreSQL component is Stateful, without image, Git source or readiness probe",
            ));
        }
        if configuration.network.endpoints.iter().any(|endpoint| {
            endpoint.component_id == component.id
                && (endpoint.port != PORT || endpoint.protocol != Protocol::Tcp)
        }) {
            return Err(Error::Invalid(
                "The endpoint of a PostgreSQL component uses TCP port 5432",
            ));
        }
        validate_environments(configuration, component)?;
        let data = configuration
            .volumes
            .iter()
            .filter_map(|volume| volume.mount.as_ref())
            .filter(|mount| {
                mount.component_id == component.id && mount.path == DATA_PATH && !mount.read_only
            })
            .count();
        if data != 1 || component.replicas > 1 {
            return Err(Error::Invalid(
                "A PostgreSQL component needs one replica and a writable volume mounted at /var/lib/postgresql/data",
            ));
        }
    }
    Ok(())
}

fn validate_environments(
    configuration: &Configuration,
    component: &Component,
) -> Result<(), Error> {
    for environment in &configuration.environments {
        if environment
            .overrides
            .get(&component.id)
            .is_some_and(|value| {
                value.image.is_some() || value.replicas.is_some_and(|count| count > 1)
            })
        {
            return Err(Error::Invalid(
                "An environment cannot change the image of a PostgreSQL component or give it several replicas",
            ));
        }
        let names = environment
            .variables
            .iter()
            .filter(|variable| variable.component_id == component.id)
            .map(|variable| variable.name.as_str())
            .chain(
                environment
                    .secret_bindings
                    .iter()
                    .filter(|binding| binding.component_id == component.id)
                    .map(|binding| binding.variable.as_str()),
            );
        for name in names {
            if DERIVED.contains(&name) {
                return Err(Error::Invalid(
                    "POSTGRES_PASSWORD, POSTGRES_USER, POSTGRES_DB and PGDATA are set by k1ss on a PostgreSQL component",
                ));
            }
        }
    }
    Ok(())
}

/// `^[a-z_][a-z0-9_]{0,62}$`: a name that needs no quoting in SQL nor in a
/// connection URL.
fn valid_identifier(name: &str) -> bool {
    name.len() <= 63
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte == b'_')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// Prepares the databases of `configuration` for the save of application
/// `app`, inside the save transaction: a database present in `previous`
/// keeps its settings exactly; a new one gets its password, either an
/// existing secret of the application shared by its environments, or a
/// generated one stored as a new secret whose ID is written in the
/// configuration.
pub(super) async fn prepare(
    db: &DatabaseTransaction,
    vault: &Path,
    app: Uuid,
    previous: Option<&Configuration>,
    configuration: &mut Configuration,
) -> Result<(), Error> {
    if let Some(previous) = previous {
        for before in &previous.components {
            let Some(settings) = &before.postgres else {
                continue;
            };
            if let Some(after) = configuration
                .components
                .iter()
                .find(|item| item.id == before.id)
                && after.postgres.as_ref() != Some(settings)
            {
                return Err(Error::Invalid(FROZEN));
            }
        }
    }
    let existing = |id: Uuid| {
        previous.is_some_and(|previous| {
            previous
                .components
                .iter()
                .any(|item| item.id == id && item.postgres.is_some())
        })
    };
    for index in 0..configuration.components.len() {
        let component = &configuration.components[index];
        if existing(component.id) {
            continue;
        }
        let Some(postgres) = &component.postgres else {
            continue;
        };
        let id = match postgres.password_secret_id {
            Some(id) => {
                shared_secret(db, vault, app, id).await?;
                id
            }
            None => {
                let name = free_name(db, app, component.name()).await?;
                secrets::create_in(db, vault, app, None, name, generate()?)
                    .await?
                    .id()
            }
        };
        if let Some(postgres) = &mut configuration.components[index].postgres {
            postgres.password_secret_id = Some(id);
        }
    }
    Ok(())
}

/// Checks that secret `id` belongs to application `app`, is shared by its
/// environments and holds a value that a connection URL carries unescaped.
async fn shared_secret(
    db: &impl ConnectionTrait,
    vault: &Path,
    app: Uuid,
    id: Uuid,
) -> Result<(), Error> {
    let stored = secret::Entity::find_by_id(id)
        .filter(secret::Column::ApplicationId.eq(app))
        .filter(secret::Column::EnvironmentId.is_null())
        .one(db)
        .await?
        .ok_or(Error::Invalid(
            "A PostgreSQL password must be a secret of this application shared by its environments",
        ))?;
    if !url_safe(&secrets::plain_value(vault, &stored)?) {
        return Err(Error::Invalid(
            "A PostgreSQL password may only use letters, digits and . _ ~ -",
        ));
    }
    Ok(())
}

/// `^[A-Za-z0-9._~-]{1,128}$`: the unreserved characters of RFC 3986.
fn url_safe(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._~-".contains(&byte))
}

/// `<component> PostgreSQL password`, followed by the first free number when
/// another application-wide secret already has that name, for instance the
/// password of a removed database of the same name.
async fn free_name(db: &impl ConnectionTrait, app: Uuid, component: &str) -> Result<String, Error> {
    let taken = secret::Entity::find()
        .filter(secret::Column::ApplicationId.eq(app))
        .filter(secret::Column::EnvironmentId.is_null())
        .all(db)
        .await?
        .into_iter()
        .map(|item| item.name)
        .collect::<HashSet<_>>();
    const SUFFIX: &str = " PostgreSQL password";
    // Secret names hold at most 128 bytes: keep room for the suffix and a
    // number.
    let mut end = component.len().min(128 - SUFFIX.len() - 4);
    while !component.is_char_boundary(end) {
        end -= 1;
    }
    let base = format!("{}{SUFFIX}", &component[..end]);
    if !taken.contains(&base) {
        return Ok(base);
    }
    (2..1000)
        .map(|number| format!("{base} {number}"))
        .find(|name| !taken.contains(name))
        .ok_or(Error::Conflict(
            "Too many secrets are named after this PostgreSQL component",
        ))
}

/// A password of 32 characters from `[A-Za-z0-9]`, safe in a connection URL,
/// drawn without modulo bias.
fn generate() -> Result<String, Error> {
    let mut password = String::with_capacity(PASSWORD_LENGTH);
    let mut bytes = [0; 64];
    while password.len() < PASSWORD_LENGTH {
        getrandom::fill(&mut bytes).map_err(|_| Error::Vault)?;
        for byte in bytes {
            // 248 = 4 * 62: larger bytes would favour the first characters.
            if byte < 248 && password.len() < PASSWORD_LENGTH {
                password.push(char::from(ALPHABET[usize::from(byte % 62)]));
            }
        }
    }
    Ok(password)
}

/// Whether secret `id` of application `app` is, or was, the password of a
/// PostgreSQL component in any revision: its value must never change, since
/// the database keeps the one it was initialised with, and a release may
/// still be restored.
pub(super) async fn password_in_use(
    db: &impl ConnectionTrait,
    app: Uuid,
    id: Uuid,
) -> Result<bool, Error> {
    let needle = format!("\"passwordSecretId\":\"{id}\"");
    for model in revision::Entity::find()
        .filter(revision::Column::ApplicationId.eq(app))
        .all(db)
        .await?
    {
        if !model.snapshot.contains(&needle) {
            continue;
        }
        let configuration: Configuration = serde_json::from_str(&model.snapshot)?;
        if configuration.components.iter().any(|component| {
            component
                .postgres
                .as_ref()
                .is_some_and(|postgres| postgres.password_secret_id == Some(id))
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The run-time variables of every database container, in this order.
pub(super) fn derived_variables(
    configuration: &Configuration,
) -> Vec<(Uuid, &'static str, String)> {
    configuration
        .components
        .iter()
        .filter_map(|component| Some((component.id, component.postgres.as_ref()?)))
        .flat_map(|(id, postgres)| {
            [
                (id, "POSTGRES_USER", postgres.user.clone()),
                (id, "POSTGRES_DB", postgres.database.clone()),
                (id, "PGDATA", PGDATA.to_owned()),
            ]
        })
        .collect()
}

/// The `POSTGRES_PASSWORD` binding of every database container, used at run
/// time only.
pub(super) fn password_bindings(configuration: &Configuration) -> Result<Vec<Binding>, Error> {
    configuration
        .components
        .iter()
        .filter_map(|component| Some((component.id, component.postgres.as_ref()?)))
        .map(|(id, postgres)| {
            Ok(Binding {
                component_id: id,
                variable: "POSTGRES_PASSWORD".to_owned(),
                secret_id: postgres
                    .password_secret_id
                    .ok_or(Error::Invalid("A PostgreSQL database has no password"))?,
                build: false,
                runtime: true,
                build_mode: secrets::BuildMode::Secret,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter};
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        database::{self, entity::application_secret as secret},
        exposure::domains::tests::insert_cluster,
    };

    const DB: &str = "4d5e6f70-8192-4a3b-9c4d-5e6f708192a3";
    const API: &str = "5e6f7081-92a3-4b4c-8d5e-6f708192a3b4";
    const VOLUME: &str = "6f708192-a3b4-4c5d-9e6f-708192a3b4c5";
    const ENVIRONMENT: &str = "708192a3-b4c5-4d6e-8f70-8192a3b4c5d6";

    /// An application with a PostgreSQL component `db`, its data volume and
    /// an `api` service, deployed to one environment on `cluster`.
    fn application(cluster: Uuid) -> Value {
        json!({
            "name": "Auberge de Marnegrise", "description": "",
            "components": [
                {"id": DB, "name": "db", "kind": "stateful", "image": null, "replicas": 1,
                 "postgres": {"version": 17, "database": "marnegrise", "user": "marnegrise"}},
                {"id": API, "name": "api", "kind": "service",
                 "image": "docker.io/library/nginx:1.27", "replicas": 1}
            ],
            "environments": [{"id": ENVIRONMENT, "name": "Production", "clusterId": cluster,
                "namespace": "", "overrides": {}}],
            "volumes": [{"id": VOLUME, "name": "data", "sizeMib": 1024,
                "mount": {"componentId": DB, "path": "/var/lib/postgresql/data", "readOnly": false}}]
        })
    }

    fn validated(config: &Value) -> anyhow::Result<Result<(), String>> {
        let mut config: Configuration = serde_json::from_value(config.clone())?;
        Ok(config.validate().map_err(|error| error.to_string()))
    }

    #[test]
    fn a_valid_postgres_component_is_accepted() -> anyhow::Result<()> {
        assert_eq!(validated(&application(Uuid::new_v4()))?, Ok(()));
        for version in [15, 16, 17, 18, 19] {
            let mut config = application(Uuid::new_v4());
            config["components"][0]["postgres"]["version"] = json!(version);
            assert_eq!(validated(&config)?, Ok(()), "{version}");
        }
        Ok(())
    }

    /// A named change that makes the configuration invalid.
    type Case = (&'static str, fn(&mut Value));

    #[test]
    fn invalid_postgres_components_are_refused() -> anyhow::Result<()> {
        let base = application(Uuid::new_v4());
        let cases: [Case; 14] = [
            ("version 14", |config| {
                config["components"][0]["postgres"]["version"] = json!(14);
            }),
            ("version 20", |config| {
                config["components"][0]["postgres"]["version"] = json!(20);
            }),
            ("endpoint on another port", |config| {
                config["network"] = json!({"endpoints": [{"id": Uuid::new_v4(), "name": "sql",
                    "componentId": DB, "port": 5433, "protocol": "tcp"}], "connections": []});
            }),
            ("without volume", |config| config["volumes"] = json!([])),
            ("read-only volume", |config| {
                config["volumes"][0]["mount"]["readOnly"] = json!(true);
            }),
            ("volume elsewhere", |config| {
                config["volumes"][0]["mount"]["path"] = json!("/var/lib/postgresql");
            }),
            ("two replicas", |config| {
                config["components"][0]["replicas"] = json!(2);
            }),
            ("two replicas in an environment", |config| {
                config["environments"][0]["overrides"] =
                    json!({DB: {"image": null, "replicas": 2}});
            }),
            ("image", |config| {
                config["components"][0]["image"] = json!("docker.io/library/postgres:17");
            }),
            ("image in an environment", |config| {
                config["environments"][0]["overrides"] =
                    json!({DB: {"image": "docker.io/library/postgres:16", "replicas": null}});
            }),
            ("Git source", |config| {
                config["components"][0]["git"] = json!({"repository": "marnegrise",
                    "branch": "main", "context": ".", "dockerfile": "Dockerfile"});
            }),
            ("version 13", |config| {
                config["components"][0]["postgres"]["version"] = json!(13);
            }),
            ("user Bad-Name", |config| {
                config["components"][0]["postgres"]["user"] = json!("Bad-Name");
            }),
            ("variable named PGDATA", |config| {
                config["environments"][0]["variables"] = json!([{"componentId": DB,
                    "name": "PGDATA", "value": "/tmp"}]);
            }),
        ];
        for (case, change) in cases {
            let mut config = base.clone();
            change(&mut config);
            assert!(validated(&config)?.is_err(), "{case}");
        }
        let mut config = base;
        config["components"][0]["postgres"]["database"] = json!("a".repeat(64));
        assert!(validated(&config)?.is_err(), "database name over 63 bytes");
        Ok(())
    }

    #[test]
    fn settings_name_the_password_of_a_saved_database() -> anyhow::Result<()> {
        let secret = Uuid::new_v4();
        let mut config = application(Uuid::new_v4());
        config["network"] = json!({"endpoints": [{"id": Uuid::new_v4(), "name": "sql",
            "componentId": DB, "port": 5432, "protocol": "tcp"}], "connections": []});
        assert_eq!(validated(&config)?, Ok(()));
        let unsaved: Configuration = serde_json::from_value(config.clone())?;
        assert!(settings(&unsaved, DB.parse()?).is_none());
        config["components"][0]["postgres"]["passwordSecretId"] = json!(secret);
        let saved: Configuration = serde_json::from_value(config)?;
        let (postgres, password) = settings(&saved, DB.parse()?).expect("a database");
        assert_eq!((postgres.user.as_str(), password), ("marnegrise", secret));
        assert!(settings(&saved, API.parse()?).is_none());
        Ok(())
    }

    struct Fixture {
        _directory: tempfile::TempDir,
        vault: tempfile::TempDir,
        db: DatabaseConnection,
        cluster: Uuid,
    }

    async fn fixture() -> anyhow::Result<Fixture> {
        let directory = tempfile::tempdir()?;
        let db = database::open(&directory.path().join("k1ss.db")).await?;
        super::super::routes::tests::insert_author(&db).await?;
        let cluster = insert_cluster(&db).await?;
        Ok(Fixture {
            _directory: directory,
            vault: tempfile::tempdir()?,
            db,
            cluster,
        })
    }

    impl Fixture {
        async fn save(
            &self,
            id: Uuid,
            generation: Option<i32>,
            configuration: &Value,
        ) -> anyhow::Result<Result<super::super::Revision, Error>> {
            let transaction = database::begin_write(&self.db).await?;
            let saved = super::super::save_with_vault(
                &transaction,
                self.vault.path(),
                id,
                generation,
                "author".to_owned(),
                serde_json::from_value(configuration.clone())?,
                None,
            )
            .await;
            if saved.is_ok() {
                transaction.commit().await?;
            }
            Ok(saved)
        }

        async fn secrets(&self, app: Uuid) -> anyhow::Result<Vec<secret::Model>> {
            Ok(secret::Entity::find()
                .filter(secret::Column::ApplicationId.eq(app))
                .all(&self.db)
                .await?)
        }
    }

    #[tokio::test]
    async fn creation_generates_a_password_that_the_response_never_shows() -> anyhow::Result<()> {
        let fixture = fixture().await?;
        let app = Uuid::new_v4();
        let revision = fixture
            .save(app, None, &application(fixture.cluster))
            .await??;
        let secrets = fixture.secrets(app).await?;
        assert_eq!(secrets.len(), 1);
        let stored = &secrets[0];
        assert_eq!(stored.name, "db PostgreSQL password");
        assert_eq!(stored.environment_id, None);
        let password = super::super::secrets::plain_value(fixture.vault.path(), stored)?;
        assert_eq!(password.len(), 32);
        assert!(password.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        assert!(url_safe(&password));

        let response = serde_json::to_value(&revision)?;
        assert_eq!(
            response["configuration"]["components"][0]["postgres"]["passwordSecretId"],
            json!(stored.id)
        );
        assert!(!response.to_string().contains(&password));

        // Saving what the API returned creates nothing.
        let returned = response["configuration"].clone();
        let again = fixture.save(app, Some(1), &returned).await??;
        assert_eq!(again.number, 1);
        assert_eq!(fixture.secrets(app).await?.len(), 1);
        let mut renamed = returned;
        renamed["description"] = json!("Booking site");
        assert_eq!(fixture.save(app, Some(1), &renamed).await??.number, 2);
        assert_eq!(fixture.secrets(app).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn the_settings_of_a_saved_database_are_frozen() -> anyhow::Result<()> {
        let fixture = fixture().await?;
        let app = Uuid::new_v4();
        let revision = fixture
            .save(app, None, &application(fixture.cluster))
            .await??;
        let saved = serde_json::to_value(&revision)?["configuration"].clone();
        let other_secret = Uuid::new_v4();
        let changes: [(&str, Value); 5] = [
            ("database", json!("other")),
            ("user", json!("other")),
            ("version", json!(18)),
            ("passwordSecretId", json!(other_secret)),
            ("passwordSecretId", Value::Null),
        ];
        for (field, value) in changes {
            let mut changed = saved.clone();
            let postgres = &mut changed["components"][0]["postgres"];
            if value.is_null() {
                postgres.as_object_mut().map(|object| object.remove(field));
            } else {
                postgres[field] = value;
            }
            let refused = fixture.save(app, Some(1), &changed).await?;
            assert_eq!(
                refused.map(|_| ()).map_err(|error| error.to_string()),
                Err("The PostgreSQL settings of an existing database cannot change".to_owned()),
                "{field}"
            );
        }
        let mut removed = saved;
        removed["components"][0]
            .as_object_mut()
            .map(|object| object.remove("postgres"));
        removed["volumes"] = json!([]);
        removed["components"][0]["image"] = json!("docker.io/library/nginx:1.27");
        assert_eq!(
            fixture
                .save(app, Some(1), &removed)
                .await?
                .map(|_| ())
                .map_err(|error| error.to_string()),
            Err(FROZEN.to_owned())
        );
        assert_eq!(fixture.secrets(app).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn removing_a_database_keeps_its_password() -> anyhow::Result<()> {
        let fixture = fixture().await?;
        let app = Uuid::new_v4();
        let revision = fixture
            .save(app, None, &application(fixture.cluster))
            .await??;
        let mut removed = serde_json::to_value(&revision)?["configuration"].clone();
        if let Some(items) = removed["components"].as_array_mut() {
            items.remove(0);
        }
        removed["volumes"] = json!([]);
        assert_eq!(fixture.save(app, Some(1), &removed).await??.number, 2);
        let secrets = fixture.secrets(app).await?;
        assert_eq!(secrets.len(), 1);
        assert_eq!(secrets[0].name, "db PostgreSQL password");
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_save_leaves_no_password() -> anyhow::Result<()> {
        let fixture = fixture().await?;
        let app = Uuid::new_v4();
        // The environment synchronisation, after the password is created,
        // refuses a missing cluster.
        let refused = fixture
            .save(app, None, &application(Uuid::new_v4()))
            .await?;
        assert_eq!(
            refused.map(|_| ()).map_err(|error| error.to_string()),
            Err("Environment cluster does not exist".to_owned())
        );
        assert!(fixture.secrets(app).await?.is_empty());
        assert_eq!(secret::Entity::find().count(&fixture.db).await?, 0);
        Ok(())
    }

    #[tokio::test]
    async fn a_deployment_binds_the_password_and_derives_the_variables() -> anyhow::Result<()> {
        use sea_orm::{ConnectionTrait, DbBackend, Statement};

        use crate::database::entity::application_deployment_operation as operation;

        let fixture = fixture().await?;
        let node = crate::exposure::domains::tests::insert_node(
            &fixture.db,
            fixture.cluster,
            false,
            None,
            None,
        )
        .await?;
        // A K3s server on the controller, which secret injection requires.
        fixture
            .db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE cluster_nodes SET role = 'server' WHERE node_id = ?",
                [node.into()],
            ))
            .await?;
        fixture
            .db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO node_network (node_id, public_key, address_slot) VALUES (?, zeroblob(32), 1)",
                [node.into()],
            ))
            .await?;
        let app = Uuid::new_v4();
        fixture
            .save(app, None, &application(fixture.cluster))
            .await??;
        let stored = fixture.secrets(app).await?.remove(0);
        let password = super::super::secrets::plain_value(fixture.vault.path(), &stored)?;

        let transaction = database::begin_write(&fixture.db).await?;
        super::super::deployment::enqueue(&transaction, app, ENVIRONMENT.parse()?, 1).await?;
        transaction.commit().await?;

        let queued = operation::Entity::find()
            .filter(operation::Column::ApplicationId.eq(app))
            .one(&fixture.db)
            .await?
            .expect("a queued deployment");
        assert!(!queued.plan.contains(&password));
        let plan: Value = serde_json::from_str(&queued.plan)?;
        assert_eq!(
            plan["bindings"],
            json!([{"component": DB, "variable": "POSTGRES_PASSWORD", "secret": stored.id,
                "version": 1}])
        );
        assert_eq!(
            plan["variables"],
            json!([
                {"component": DB, "name": "POSTGRES_USER", "value": "marnegrise"},
                {"component": DB, "name": "POSTGRES_DB", "value": "marnegrise"},
                {"component": DB, "name": "PGDATA", "value": "/var/lib/postgresql/data/pgdata"}
            ])
        );
        let workload = &plan["workloads"][0];
        assert_eq!(workload["image"], "postgres:17");
        assert_eq!(
            workload["postgres"],
            json!({"version": 17, "database": "marnegrise", "user": "marnegrise"})
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_new_database_reuses_only_a_shared_secret_of_its_application() -> anyhow::Result<()> {
        let fixture = fixture().await?;
        let app = Uuid::new_v4();
        let first = fixture
            .save(app, None, &application(fixture.cluster))
            .await??;
        let saved = serde_json::to_value(&first)?["configuration"].clone();
        let password = saved["components"][0]["postgres"]["passwordSecretId"].clone();

        let mut foreign = application(fixture.cluster);
        foreign["environments"][0]["id"] = json!(Uuid::new_v4());
        foreign["components"][0]["postgres"]["passwordSecretId"] = password.clone();
        let refused = fixture.save(Uuid::new_v4(), None, &foreign).await?;
        assert!(matches!(refused, Err(Error::Invalid(_))));

        // A second database named like the first gets its own password under
        // a free name; a third one may reuse the first password.
        let mut second = saved;
        for (name, database, password) in [
            ("db", "archive", Value::Null),
            ("audit", "audit", password.clone()),
        ] {
            let component = Uuid::new_v4();
            let mut postgres = json!({"version": 16, "database": database, "user": database});
            if !password.is_null() {
                postgres["passwordSecretId"] = password;
            }
            if let Some(items) = second["components"].as_array_mut() {
                items.push(json!({"id": component, "name": name, "kind": "stateful",
                    "image": null, "replicas": 1, "postgres": postgres}));
            }
            if let Some(items) = second["volumes"].as_array_mut() {
                items.push(json!({"id": Uuid::new_v4(), "name": database, "sizeMib": 512, "mount":
                    {"componentId": component, "path": "/var/lib/postgresql/data", "readOnly": false}}));
            }
        }
        let revision = fixture.save(app, Some(1), &second).await??;
        let secrets = fixture.secrets(app).await?;
        let mut names = secrets
            .iter()
            .map(|item| item.name.as_str())
            .collect::<Vec<_>>();
        names.sort_unstable();
        assert_eq!(
            names,
            ["db PostgreSQL password", "db PostgreSQL password 2"]
        );
        let saved = serde_json::to_value(&revision)?;
        let components = &saved["configuration"]["components"];
        assert_eq!(components[0]["postgres"]["passwordSecretId"], password);
        assert_ne!(components[2]["postgres"]["passwordSecretId"], password);
        assert_eq!(components[3]["postgres"]["passwordSecretId"], password);
        Ok(())
    }

    #[tokio::test]
    async fn a_provided_password_must_be_safe_in_a_connection_url() -> anyhow::Result<()> {
        let fixture = fixture().await?;
        let app = Uuid::new_v4();
        let first = fixture
            .save(app, None, &application(fixture.cluster))
            .await??;
        let saved = serde_json::to_value(&first)?["configuration"].clone();
        let unsafe_value = "p@ss/word:Vaulnaire";
        let transaction = database::begin_write(&fixture.db).await?;
        let mut ids = Vec::new();
        for (name, value) in [("unsafe", unsafe_value), ("safe", "Marnegrise.2026_~-ok")] {
            ids.push(
                super::super::secrets::create_in(
                    &transaction,
                    fixture.vault.path(),
                    app,
                    None,
                    name.to_owned(),
                    value.to_owned(),
                )
                .await?
                .id(),
            );
        }
        transaction.commit().await?;
        let with = |secret: Uuid| {
            let mut config = saved.clone();
            let component = Uuid::new_v4();
            if let Some(items) = config["components"].as_array_mut() {
                items.push(json!({"id": component, "name": "audit", "kind": "stateful",
                    "image": null, "replicas": 1, "postgres": {"version": 18,
                    "database": "audit", "user": "audit", "passwordSecretId": secret}}));
            }
            if let Some(items) = config["volumes"].as_array_mut() {
                items.push(json!({"id": Uuid::new_v4(), "name": "audit", "sizeMib": 512, "mount":
                    {"componentId": component, "path": "/var/lib/postgresql/data", "readOnly": false}}));
            }
            config
        };
        let refused = fixture.save(app, Some(1), &with(ids[0])).await?;
        let message = refused.map(|_| ()).map_err(|error| error.to_string());
        assert_eq!(
            message,
            Err("A PostgreSQL password may only use letters, digits and . _ ~ -".to_owned())
        );
        assert!(!format!("{message:?}").contains(unsafe_value));
        assert_eq!(fixture.save(app, Some(1), &with(ids[1])).await??.number, 2);
        Ok(())
    }

    #[tokio::test]
    async fn a_database_password_cannot_be_rotated() -> anyhow::Result<()> {
        let fixture = fixture().await?;
        let app = Uuid::new_v4();
        fixture
            .save(app, None, &application(fixture.cluster))
            .await??;
        let stored = fixture.secrets(app).await?.remove(0);
        let transaction = database::begin_write(&fixture.db).await?;
        let rotated = super::super::secrets::rotate(
            &transaction,
            app,
            stored.id,
            stored.version,
            "another value".to_owned(),
        )
        .await;
        assert_eq!(
            rotated.map(|_| ()).map_err(|error| error.to_string()),
            Err("This password belongs to a PostgreSQL database".to_owned())
        );
        assert_eq!(
            secret::Entity::find()
                .filter(secret::Column::Version.eq(1))
                .count(&transaction)
                .await?,
            1
        );
        Ok(())
    }
}
