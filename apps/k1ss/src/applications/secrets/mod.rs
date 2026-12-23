mod vault;

use std::{collections::HashSet, path::Path};

use base64::{Engine, engine::general_purpose::STANDARD};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseTransaction,
    DbBackend, EntityTrait, IntoActiveModel, QueryFilter, QueryOrder, Statement,
    entity::prelude::DateTimeUtc,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Configuration, Error, deployment};
use crate::database::entity::{
    application, application_environment as environment, application_secret as secret,
};

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Binding {
    pub(super) component_id: Uuid,
    pub(super) variable: String,
    pub(super) secret_id: Uuid,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) build: bool,
    #[serde(default = "enabled", skip_serializing_if = "is_true")]
    pub(super) runtime: bool,
    #[serde(default, skip_serializing_if = "BuildMode::is_secret")]
    pub(super) build_mode: BuildMode,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum BuildMode {
    #[default]
    Secret,
    Argument,
}

impl BuildMode {
    fn is_secret(&self) -> bool {
        *self == Self::Secret
    }
}

fn enabled() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Resolved {
    pub(super) component: Uuid,
    pub(super) variable: String,
    pub(super) secret: Uuid,
    pub(super) version: i32,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Material {
    pub(super) id: Uuid,
    pub(super) version: i32,
    pub(super) encoded: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Metadata {
    id: Uuid,
    name: String,
    environment_id: Option<Uuid>,
    version: i32,
    updated_at: DateTimeUtc,
}

impl From<secret::Model> for Metadata {
    fn from(model: secret::Model) -> Self {
        Self {
            id: model.id,
            name: model.name,
            environment_id: model.environment_id,
            version: model.version,
            updated_at: model.updated_at,
        }
    }
}

pub(super) fn validate_bindings(
    bindings: &[Binding],
    components: &HashSet<Uuid>,
    sources: &HashSet<Uuid>,
) -> Result<(), Error> {
    if bindings.len() > 64 {
        return Err(Error::Invalid(
            "An environment can define at most 64 secret bindings",
        ));
    }
    let mut existing = HashSet::new();
    for binding in bindings {
        if !components.contains(&binding.component_id)
            || binding.secret_id.is_nil()
            || !valid_variable(&binding.variable)
            || !existing.insert((binding.component_id, binding.variable.as_str()))
        {
            return Err(Error::Invalid(
                "Each secret binding needs a component, a secret and a unique environment variable",
            ));
        }
        validate_usage(
            binding.build,
            binding.runtime,
            binding.component_id,
            sources,
        )?;
        if binding.build_mode == BuildMode::Argument && !binding.build {
            return Err(Error::Invalid(
                "Only a secret used at build time can be passed as a build argument",
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_usage(
    build: bool,
    runtime: bool,
    component: Uuid,
    sources: &HashSet<Uuid>,
) -> Result<(), Error> {
    if !build && !runtime {
        return Err(Error::Invalid(
            "A variable must be used at build time, at run time or both",
        ));
    }
    if build && !sources.contains(&component) {
        return Err(Error::Invalid("Build variables need a Git source"));
    }
    Ok(())
}

pub(super) fn valid_variable(name: &str) -> bool {
    name.len() <= 128
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(super) async fn validate_scope(
    db: &DatabaseTransaction,
    app: Uuid,
    configuration: &Configuration,
) -> Result<(), Error> {
    for environment in &configuration.environments {
        for binding in &environment.secret_bindings {
            scoped(db, app, environment.id, binding.secret_id).await?;
        }
    }
    Ok(())
}

pub(super) async fn scoped(
    db: &impl ConnectionTrait,
    app: Uuid,
    environment: Uuid,
    id: Uuid,
) -> Result<secret::Model, Error> {
    secret::Entity::find_by_id(id)
        .filter(secret::Column::ApplicationId.eq(app))
        .one(db)
        .await?
        .filter(|secret| {
            secret
                .environment_id
                .is_none_or(|assigned| assigned == environment)
        })
        .ok_or(Error::Invalid(
            "A referenced secret is unavailable in this environment",
        ))
}

/// The run-time bindings of `target` followed by `derived`, those the
/// controller adds such as PostgreSQL passwords, at their current versions.
pub(super) async fn resolve(
    db: &DatabaseTransaction,
    app: Uuid,
    target: &super::configuration::Environment,
    derived: &[Binding],
) -> Result<Vec<Resolved>, Error> {
    let bindings = target.runtime_bindings().chain(derived).collect::<Vec<_>>();
    if !bindings.is_empty() {
        let local = db.query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT 1 FROM cluster_nodes JOIN node_network USING (node_id)
             WHERE cluster_nodes.cluster_id = ? AND cluster_nodes.role = 'server' AND node_network.address_slot = 1",
            [target.cluster_id.into()],
        )).await?;
        if local.is_none() {
            return Err(Error::Conflict(
                "Secret injection currently requires a K3s server on the controller",
            ));
        }
    }
    let mut result = Vec::new();
    for binding in bindings {
        let secret = scoped(db, app, target.id, binding.secret_id).await?;
        result.push(Resolved {
            component: binding.component_id,
            variable: binding.variable.clone(),
            secret: secret.id,
            version: secret.version,
        });
    }
    Ok(result)
}

pub(crate) async fn list(db: &impl ConnectionTrait, app: Uuid) -> Result<Vec<Metadata>, Error> {
    Ok(secret::Entity::find()
        .filter(secret::Column::ApplicationId.eq(app))
        .order_by_asc(secret::Column::Name)
        .all(db)
        .await?
        .into_iter()
        .map(Into::into)
        .collect())
}

impl Metadata {
    pub(super) fn id(&self) -> Uuid {
        self.id
    }
}

pub(crate) async fn create(
    db: &DatabaseTransaction,
    app: Uuid,
    environment_id: Option<Uuid>,
    name: String,
    value: String,
) -> Result<Metadata, Error> {
    create_in(
        db,
        Path::new(crate::path::DATA_DIR),
        app,
        environment_id,
        name,
        value,
    )
    .await
}

/// [`create`], with the key kept in `directory`.
pub(super) async fn create_in(
    db: &DatabaseTransaction,
    directory: &Path,
    app: Uuid,
    environment_id: Option<Uuid>,
    mut name: String,
    value: String,
) -> Result<Metadata, Error> {
    validate_value(&value)?;
    super::configuration::validate_name(&mut name)?;
    if application::Entity::find_by_id(app)
        .one(db)
        .await?
        .is_none()
    {
        return Err(Error::NotFound);
    }
    if let Some(id) = environment_id
        && environment::Entity::find_by_id(id)
            .filter(environment::Column::ApplicationId.eq(app))
            .one(db)
            .await?
            .is_none()
    {
        return Err(Error::Invalid(
            "Secret environment does not belong to this application",
        ));
    }
    let id = Uuid::new_v4();
    let can_initialize = secret::Entity::find().one(db).await?.is_none();
    let key = vault::key(directory, can_initialize).map_err(|_| Error::Vault)?;
    let ciphertext = vault::encrypt(&key, &aad(id, app, environment_id, 1), value.into_bytes())
        .map_err(|_| Error::Vault)?;
    let model = secret::ActiveModel {
        id: Set(id),
        application_id: Set(app),
        environment_id: Set(environment_id),
        name: Set(name),
        version: Set(1),
        ciphertext: Set(ciphertext),
        updated_at: Set(now()),
    }
    .insert(db)
    .await
    .map_err(|error| {
        if matches!(
            error.sql_err(),
            Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
        ) {
            Error::Conflict("A secret already has this name in the selected scope")
        } else {
            error.into()
        }
    })?;
    Ok(model.into())
}

pub(crate) async fn rotate(
    db: &DatabaseTransaction,
    app: Uuid,
    id: Uuid,
    expected: i32,
    value: String,
) -> Result<Metadata, Error> {
    validate_value(&value)?;
    let current = secret::Entity::find_by_id(id)
        .filter(secret::Column::ApplicationId.eq(app))
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    if super::postgres::password_in_use(db, app, id).await? {
        return Err(Error::Conflict(super::postgres::IN_USE));
    }
    if current.version != expected {
        return Err(Error::Conflict(
            "The secret changed. Reload before rotating.",
        ));
    }
    let next = current
        .version
        .checked_add(1)
        .ok_or(Error::Conflict("Secret version limit reached"))?;
    let key = vault::key(Path::new(crate::path::DATA_DIR), false).map_err(|_| Error::Vault)?;
    let ciphertext = vault::encrypt(
        &key,
        &aad(id, app, current.environment_id, next),
        value.into_bytes(),
    )
    .map_err(|_| Error::Vault)?;
    deployment::queue_secret_rotation(db, app, id, next).await?;
    let mut update = current.into_active_model();
    update.version = Set(next);
    update.ciphertext = Set(ciphertext);
    update.updated_at = Set(now());
    Ok(update.update(db).await?.into())
}

pub(super) async fn materialize(
    db: &impl ConnectionTrait,
    cluster: Uuid,
    target: Uuid,
    bindings: &[Resolved],
) -> Result<Vec<Material>, Error> {
    if bindings.is_empty() {
        return Ok(Vec::new());
    }
    let environment = environment::Entity::find_by_id(target)
        .filter(environment::Column::ClusterId.eq(cluster))
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    let key = vault::key(Path::new(crate::path::DATA_DIR), false).map_err(|_| Error::Vault)?;
    let mut materials = Vec::new();
    let mut seen = HashSet::new();
    for binding in bindings {
        if !seen.insert(binding.secret) {
            continue;
        }
        let secret = scoped(db, environment.application_id, target, binding.secret).await?;
        if secret.version != binding.version {
            return Err(Error::Conflict("A required secret version is unavailable"));
        }
        let encoded = vault::decrypt(
            &key,
            &aad(
                secret.id,
                secret.application_id,
                secret.environment_id,
                secret.version,
            ),
            &secret.ciphertext,
        )
        .map_err(|_| Error::Vault)?;
        materials.push(Material {
            id: secret.id,
            version: secret.version,
            encoded,
        });
    }
    Ok(materials)
}

/// The value of every secret build input, at the version the build was queued
/// with, for buildctl only: it stays in memory. A database URL gets its full
/// value, password included. Errors name the variable, never the value.
pub(crate) async fn build_values(
    db: &impl ConnectionTrait,
    app: Uuid,
    environment: Uuid,
    inputs: Vec<super::BuildInput>,
) -> Result<Vec<(super::BuildInput, Option<String>)>, String> {
    build_values_in(
        db,
        Path::new(crate::path::DATA_DIR),
        app,
        environment,
        inputs,
    )
    .await
}

/// [`build_values`], with the key kept in `directory`.
pub(super) async fn build_values_in(
    db: &impl ConnectionTrait,
    directory: &Path,
    app: Uuid,
    environment: Uuid,
    inputs: Vec<super::BuildInput>,
) -> Result<Vec<(super::BuildInput, Option<String>)>, String> {
    let mut key = None;
    let mut values = Vec::with_capacity(inputs.len());
    for input in inputs {
        let (id, version) = match &input.kind {
            super::InputKind::Plain(_) => {
                values.push((input, None));
                continue;
            }
            super::InputKind::Secret { id, version, .. }
            | super::InputKind::DatabaseUrl { id, version, .. } => (*id, *version),
        };
        let name = &input.name;
        if version == 0 {
            return Err(format!("The secret bound to {name} has no current version"));
        }
        let secret = scoped(db, app, environment, id)
            .await
            .map_err(|_| format!("The secret bound to {name} is unavailable"))?;
        if secret.version != version {
            return Err(format!(
                "The secret bound to {name} changed since this build was queued"
            ));
        }
        if key.is_none() {
            key = Some(
                vault::key(directory, false)
                    .map_err(|_| "Application secret storage is unavailable".to_owned())?,
            );
        }
        let Some(key) = key.as_ref() else {
            continue;
        };
        let value = vault::decrypt(
            key,
            &aad(
                secret.id,
                secret.application_id,
                secret.environment_id,
                secret.version,
            ),
            &secret.ciphertext,
        )
        .ok()
        .and_then(|encoded| STANDARD.decode(encoded).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(|| format!("The secret bound to {name} cannot be decrypted"))?;
        let value = match &input.kind {
            super::InputKind::DatabaseUrl {
                user,
                host,
                database,
                ..
            } => super::connection_variables::url(user, &value, host, database),
            _ => value,
        };
        values.push((input, Some(value)));
    }
    Ok(values)
}

fn validate_value(value: &str) -> Result<(), Error> {
    if value.is_empty() || value.len() > 2048 || value.contains('\0') {
        return Err(Error::Invalid(
            "A secret value must contain 1 to 2048 bytes and no NUL",
        ));
    }
    Ok(())
}

fn aad(id: Uuid, application: Uuid, environment: Option<Uuid>, version: i32) -> Vec<u8> {
    format!("k1ss:application-secret:v1:{id}:{application}:{environment:?}:{version}").into_bytes()
}

fn now() -> DateTimeUtc {
    DateTimeUtc::from(std::time::SystemTime::now())
}

/// The plain value of a stored secret, read with the key in `directory`.
/// Errors never carry the value.
pub(super) fn plain_value(directory: &Path, secret: &secret::Model) -> Result<String, Error> {
    let key = vault::key(directory, false).map_err(|_| Error::Vault)?;
    vault::decrypt(
        &key,
        &aad(
            secret.id,
            secret.application_id,
            secret.environment_id,
            secret.version,
        ),
        &secret.ciphertext,
    )
    .ok()
    .and_then(|encoded| STANDARD.decode(encoded).ok())
    .and_then(|bytes| String::from_utf8(bytes).ok())
    .ok_or(Error::Vault)
}
