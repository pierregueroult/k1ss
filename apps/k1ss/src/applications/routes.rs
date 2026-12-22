//! Public routes of an environment: a hostname and a path served by a TCP
//! endpoint of the application. Each hostname is reserved for one environment
//! of the fleet in `public_hostnames`, where its DNS check is recorded.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, EntityTrait, QueryFilter, prelude::DateTimeUtc,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    Configuration, Error,
    configuration::Environment,
    networking::{Network, Protocol},
};
use crate::{
    database::entity::{
        application, application_environment, application_revision,
        domain::{self, DomainStatus},
        public_hostname,
    },
    exposure::{cert_manager::CertificateStatus, names},
};

/// An environment serves at most this many routes.
const MAX_ROUTES: usize = 32;
const USED: &str = "Hostname is already used";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Route {
    pub(crate) id: Uuid,
    pub(crate) endpoint_id: Uuid,
    pub(crate) hostname: String,
    /// The path prefix; empty means `/`.
    #[serde(default)]
    pub(crate) path: String,
}

/// A route whose hostname, and domain when it has one, passed its DNS check,
/// with the Service that serves it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ActiveRoute {
    pub(crate) route: Route,
    pub(crate) port: u16,
    pub(crate) service: String,
}

/// Checks the routes of one environment and normalizes their hostname and
/// path. The database rules (domains, fleet-wide uniqueness) apply at save.
pub(super) fn validate(environment: &mut Environment, network: &Network) -> Result<(), Error> {
    if environment.routes.len() > MAX_ROUTES {
        return Err(Error::Invalid(
            "An environment can define at most 32 routes",
        ));
    }
    let mut ids = HashSet::new();
    let mut pairs = HashSet::new();
    for route in &mut environment.routes {
        if route.id.is_nil() || !ids.insert(route.id) {
            return Err(Error::Invalid("Route IDs must be unique and non-empty"));
        }
        if !network
            .endpoints
            .iter()
            .any(|endpoint| endpoint.id == route.endpoint_id && endpoint.protocol == Protocol::Tcp)
        {
            return Err(Error::Invalid(
                "A route needs a TCP endpoint of this application",
            ));
        }
        route.hostname = names::valid_hostname(&route.hostname, None).map_err(Error::Invalid)?;
        route.path = names::valid_path(&route.path).map_err(Error::Invalid)?;
        if !pairs.insert((route.hostname.clone(), route.path.clone())) {
            return Err(Error::Invalid(
                "Each hostname and path pair must be unique in an environment",
            ));
        }
    }
    Ok(())
}

/// A hostname belongs to one environment only.
pub(super) fn validate_hostnames(environments: &[Environment]) -> Result<(), Error> {
    let mut owners = HashMap::new();
    for environment in environments {
        for route in &environment.routes {
            if *owners
                .entry(route.hostname.as_str())
                .or_insert(environment.id)
                != environment.id
            {
                return Err(Error::Invalid("A hostname belongs to one environment only"));
            }
        }
    }
    Ok(())
}

/// Rewrites the hostnames of the application inside the save transaction. A
/// hostname kept in the same environment keeps its DNS check; a new one starts
/// `pending`. A new hostname under a declared domain needs the most specific
/// such domain to be verified and attached to the environment's cluster; a
/// hostname outside every declared domain is a custom hostname.
pub(super) async fn sync(
    db: &DatabaseTransaction,
    application: Uuid,
    configuration: &Configuration,
    controller: Option<&str>,
) -> Result<(), Error> {
    let mut desired = BTreeMap::new();
    for environment in &configuration.environments {
        for route in &environment.routes {
            names::valid_hostname(&route.hostname, controller).map_err(Error::Invalid)?;
            desired.insert(route.hostname.as_str(), environment);
        }
    }
    let mut kept = HashSet::new();
    for row in public_hostname::Entity::find()
        .filter(public_hostname::Column::ApplicationId.eq(application))
        .all(db)
        .await?
    {
        if desired
            .get(row.hostname.as_str())
            .is_some_and(|environment| environment.id == row.environment_id)
        {
            kept.insert(row.hostname);
        } else {
            public_hostname::Entity::delete_by_id(row.hostname)
                .exec(db)
                .await?;
        }
    }
    desired.retain(|hostname, _| !kept.contains(*hostname));
    if desired.is_empty() {
        return Ok(());
    }
    let domains = domain::Entity::find().all(db).await?;
    for (hostname, environment) in desired {
        let owner = owning_domain(&domains, hostname);
        if owner.is_some_and(|domain| {
            domain.status != DomainStatus::Verified || domain.cluster_id != environment.cluster_id
        }) {
            return Err(Error::Invalid("Use a verified domain of this cluster"));
        }
        if public_hostname::Entity::find_by_id(hostname)
            .one(db)
            .await?
            .is_some()
        {
            return Err(Error::Conflict(USED));
        }
        public_hostname::ActiveModel {
            hostname: Set(hostname.to_owned()),
            application_id: Set(application),
            environment_id: Set(environment.id),
            domain_id: Set(owner.map(|domain| domain.id)),
            status: Set(DomainStatus::Pending),
            message: Set(None),
            checked_at: Set(None),
            verified_at: Set(None),
        }
        .insert(db)
        .await
        .map_err(|error| {
            if matches!(
                error.sql_err(),
                Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
            ) {
                Error::Conflict(USED)
            } else {
                error.into()
            }
        })?;
    }
    Ok(())
}

/// The most specific declared domain that holds `hostname`, the domain itself
/// included.
fn owning_domain<'a>(domains: &'a [domain::Model], hostname: &str) -> Option<&'a domain::Model> {
    domains
        .iter()
        .filter(|domain| domain.name == hostname || names::is_within(hostname, &domain.name))
        .max_by_key(|domain| domain.name.len())
}

/// How long a name that was verified keeps its routes once its DNS check
/// fails, so that a transient DNS change neither takes the routes down nor
/// costs their certificates, which Let's Encrypt issues at most 5 times a
/// week for the same names.
const GRACE_SECONDS: i64 = 60 * 60;

/// Whether a name passed its DNS check, or did less than an hour ago.
fn is_verified(status: &DomainStatus, verified_at: Option<DateTimeUtc>, now: DateTimeUtc) -> bool {
    *status == DomainStatus::Verified
        || verified_at.is_some_and(|at| (now - at).num_seconds() < GRACE_SECONDS)
}

fn is_active(
    hostname: &public_hostname::Model,
    domain: Option<&domain::Model>,
    now: DateTimeUtc,
) -> bool {
    is_verified(&hostname.status, hostname.verified_at, now)
        && domain.is_none_or(|domain| is_verified(&domain.status, domain.verified_at, now))
}

async fn current_configuration(
    db: &impl ConnectionTrait,
    application: Uuid,
) -> Result<Option<Configuration>, Error> {
    let Some(application) = application::Entity::find_by_id(application).one(db).await? else {
        return Ok(None);
    };
    let Some(revision) =
        application_revision::Entity::find_by_id((application.id, application.generation))
            .one(db)
            .await?
    else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_str(&revision.snapshot)?))
}

/// The routes of the environment's current configuration whose hostname is
/// verified and, under a declared domain, whose domain is verified too.
pub(crate) async fn active(
    db: &impl ConnectionTrait,
    environment_id: Uuid,
) -> Result<Vec<ActiveRoute>, Error> {
    let Some(environment) = application_environment::Entity::find_by_id(environment_id)
        .one(db)
        .await?
    else {
        return Ok(Vec::new());
    };
    let Some(configuration) = current_configuration(db, environment.application_id).await? else {
        return Ok(Vec::new());
    };
    let now = super::deployment::now();
    let verified = public_hostname::Entity::find()
        .find_also_related(domain::Entity)
        .filter(public_hostname::Column::EnvironmentId.eq(environment_id))
        .all(db)
        .await?
        .into_iter()
        .filter(|(hostname, domain)| is_active(hostname, domain.as_ref(), now))
        .map(|(hostname, _)| hostname.hostname)
        .collect::<HashSet<_>>();
    Ok(routes_of(&configuration, environment_id, &verified))
}

/// The routes of `environment_id` in `configuration` whose hostname is in
/// `verified`, with the Service of their endpoint.
fn routes_of(
    configuration: &Configuration,
    environment_id: Uuid,
    verified: &HashSet<String>,
) -> Vec<ActiveRoute> {
    let Some(environment) = configuration
        .environments
        .iter()
        .find(|item| item.id == environment_id)
    else {
        return Vec::new();
    };
    environment
        .routes
        .iter()
        .filter(|route| verified.contains(&route.hostname))
        .filter_map(|route| {
            let endpoint = configuration
                .network
                .endpoints
                .iter()
                .find(|endpoint| endpoint.id == route.endpoint_id)?;
            Some(ActiveRoute {
                route: route.clone(),
                port: endpoint.port,
                service: format!("endpoint-{}", endpoint.id.simple()),
            })
        })
        .collect()
}

/// The active routes of every environment that has one.
pub(crate) type ActiveSets = BTreeMap<Uuid, Vec<ActiveRoute>>;

/// Every active route of the fleet, read with one query for the hostnames
/// and their domains and one for the current configurations that have a
/// verified hostname.
pub(crate) async fn active_sets(db: &impl ConnectionTrait) -> Result<ActiveSets, Error> {
    let now = super::deployment::now();
    let mut verified = BTreeMap::<Uuid, (Uuid, HashSet<String>)>::new();
    for (hostname, domain) in public_hostname::Entity::find()
        .find_also_related(domain::Entity)
        .all(db)
        .await?
    {
        if is_active(&hostname, domain.as_ref(), now) {
            verified
                .entry(hostname.environment_id)
                .or_insert_with(|| (hostname.application_id, HashSet::new()))
                .1
                .insert(hostname.hostname);
        }
    }
    if verified.is_empty() {
        return Ok(ActiveSets::new());
    }
    let mut configurations = HashMap::new();
    for row in db
        .query_all_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Sqlite,
            "SELECT applications.id, application_revisions.snapshot
             FROM applications
             JOIN application_revisions
                ON application_revisions.application_id = applications.id
                AND application_revisions.number = applications.generation
             WHERE applications.id IN (
                SELECT application_id FROM public_hostnames
                WHERE status = 'verified' OR verified_at IS NOT NULL)",
        ))
        .await?
    {
        let id = row.try_get_by_index::<Uuid>(0)?;
        let snapshot = row.try_get_by_index::<String>(1)?;
        configurations.insert(id, serde_json::from_str::<Configuration>(&snapshot)?);
    }
    Ok(verified
        .into_iter()
        .filter_map(|(environment, (application, hostnames))| {
            let configuration = configurations.get(&application)?;
            let routes = routes_of(configuration, environment, &hostnames);
            (!routes.is_empty()).then_some((environment, routes))
        })
        .collect())
}

/// The active routes of an environment that its last successful deployment
/// applied, the only ones worth probing, and when that deployment ended.
pub(crate) struct Served {
    pub(crate) environment: Uuid,
    pub(crate) cluster: Uuid,
    pub(crate) routes: Vec<ActiveRoute>,
    pub(crate) since: DateTimeUtc,
}

/// The routes that are active and served now, by environment.
pub(crate) async fn served(db: &impl ConnectionTrait) -> Result<Vec<Served>, Error> {
    let mut all = Vec::new();
    for (environment, active) in active_sets(db).await? {
        let Some((applied, since)) = super::deployment::exposure::served(db, environment).await?
        else {
            continue;
        };
        let Some(target) = application_environment::Entity::find_by_id(environment)
            .one(db)
            .await?
        else {
            continue;
        };
        let routes = active
            .into_iter()
            .filter(|item| applied.iter().any(|sent| sent.route == item.route))
            .collect::<Vec<_>>();
        if !routes.is_empty() {
            all.push(Served {
                environment,
                cluster: target.cluster_id,
                routes,
                since,
            });
        }
    }
    Ok(all)
}

/// Brings the public routes of every environment in line with its DNS
/// checks: an environment whose last deployment applied other routes than
/// those active now is deployed again with its current release. The state is
/// compared, not a change, so a route that became active while an operation
/// ran, or whose redeploy could not be queued, is caught up by the next call.
/// A failure on one environment does not stop the others.
pub(crate) async fn converge(db: &DatabaseConnection) -> Result<(), Error> {
    let sets = active_sets(db).await?;
    let mut environments = sets.keys().copied().collect::<BTreeSet<_>>();
    environments.extend(super::deployment::exposure::recorded_environments(db).await?);
    for environment in environments {
        let active = sets.get(&environment).map_or(&[][..], Vec::as_slice);
        let outcome = async {
            let transaction = crate::database::begin_write(db).await?;
            super::deployment::reconciliation::converge_routes(&transaction, environment, active)
                .await?;
            transaction.commit().await?;
            Ok::<_, Error>(())
        }
        .await;
        if let Err(error) = outcome {
            eprintln!("Failed to update the public routes of environment {environment}: {error}");
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum State {
    /// The hostname, or its domain, has not passed its DNS check.
    WaitingDns,
    Active,
}

/// The certificate of an active route, as cert-manager reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum CertificateState {
    Issued,
    Pending,
    Failed,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RouteStatus {
    #[serde(flatten)]
    route: Route,
    status: State,
    /// The DNS check of the hostname itself.
    dns_status: DomainStatus,
    /// Why the route is not active yet.
    message: Option<String>,
    checked_at: Option<DateTimeUtc>,
    /// Absent while the route is not active and has no certificate.
    certificate: Option<CertificateState>,
    certificate_message: Option<String>,
    /// The last HTTPS probe of an active route, absent before the first one.
    reachable: Option<bool>,
    reachable_message: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EnvironmentRoutes {
    environment_id: Uuid,
    routes: Vec<RouteStatus>,
}

/// The last probe of a route: whether it answered over HTTPS, and why not.
type Probe = (bool, Option<String>);

/// What the clusters and the probes say about the routes of the application:
/// the certificates by namespace and name, and the probes by route.
struct Observations {
    namespaces: HashMap<Uuid, String>,
    certificates: HashMap<(String, String), CertificateStatus>,
    probes: HashMap<Uuid, Probe>,
}

async fn observations(db: &DatabaseConnection, application: Uuid) -> Result<Observations, Error> {
    let environments = application_environment::Entity::find()
        .filter(application_environment::Column::ApplicationId.eq(application))
        .all(db)
        .await?;
    let mut certificates = HashMap::new();
    for row in db
        .query_all_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Sqlite,
            "SELECT certificates FROM clusters WHERE certificates IS NOT NULL AND id IN (
                SELECT cluster_id FROM application_environments WHERE application_id = ?)",
            [application.into()],
        ))
        .await?
    {
        let listed: Vec<CertificateStatus> =
            serde_json::from_str(&row.try_get_by_index::<String>(0)?)?;
        for certificate in listed {
            certificates.insert(
                (certificate.namespace.clone(), certificate.name.clone()),
                certificate,
            );
        }
    }
    let mut probes = HashMap::new();
    for row in db
        .query_all_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Sqlite,
            "SELECT route_id, reachable, message FROM public_route_probes
             WHERE environment_id IN (
                SELECT id FROM application_environments WHERE application_id = ?)",
            [application.into()],
        ))
        .await?
    {
        probes.insert(
            row.try_get_by_index::<Uuid>(0)?,
            (
                row.try_get_by_index::<bool>(1)?,
                row.try_get_by_index::<Option<String>>(2)?,
            ),
        );
    }
    Ok(Observations {
        namespaces: environments
            .into_iter()
            .map(|environment| (environment.id, environment.namespace))
            .collect(),
        certificates,
        probes,
    })
}

/// The name of the Ingress of a route; its TLS Secret and Certificate add
/// `-tls`.
pub(crate) fn ingress_name(route: Uuid) -> String {
    format!("route-{}", route.simple())
}

impl Observations {
    fn certificate(
        &self,
        environment: Uuid,
        route: Uuid,
        active: bool,
    ) -> (Option<CertificateState>, Option<String>) {
        let found = self.namespaces.get(&environment).and_then(|namespace| {
            self.certificates
                .get(&(namespace.clone(), format!("{}-tls", ingress_name(route))))
        });
        match found {
            Some(certificate) if certificate.ready => (Some(CertificateState::Issued), None),
            Some(certificate) => (
                Some(if certificate.failed {
                    CertificateState::Failed
                } else {
                    CertificateState::Pending
                }),
                certificate.message.clone(),
            ),
            None if active => (Some(CertificateState::Pending), None),
            None => (None, None),
        }
    }
}

/// The routes of every environment of the application's current
/// configuration, with their state.
pub(crate) async fn statuses(
    db: &DatabaseConnection,
    application: Uuid,
) -> Result<Vec<EnvironmentRoutes>, Error> {
    let configuration = current_configuration(db, application)
        .await?
        .ok_or(Error::NotFound)?;
    let hostnames = public_hostname::Entity::find()
        .find_also_related(domain::Entity)
        .filter(public_hostname::Column::ApplicationId.eq(application))
        .all(db)
        .await?
        .into_iter()
        .map(|(hostname, domain)| {
            (
                (hostname.hostname.clone(), hostname.environment_id),
                (hostname, domain),
            )
        })
        .collect::<HashMap<_, _>>();
    let observed = observations(db, application).await?;
    let now = super::deployment::now();
    Ok(configuration
        .environments
        .into_iter()
        .map(|environment| EnvironmentRoutes {
            environment_id: environment.id,
            routes: environment
                .routes
                .into_iter()
                .map(|route| {
                    let (status, dns_status, message, checked_at) =
                        match hostnames.get(&(route.hostname.clone(), environment.id)) {
                            Some((hostname, domain)) => {
                                let message = if hostname.status != DomainStatus::Verified {
                                    hostname.message.clone()
                                } else {
                                    domain
                                        .as_ref()
                                        .filter(|domain| domain.status != DomainStatus::Verified)
                                        .map(|domain| {
                                            format!("The domain {} is not verified", domain.name)
                                        })
                                };
                                let state = if is_active(hostname, domain.as_ref(), now) {
                                    State::Active
                                } else {
                                    State::WaitingDns
                                };
                                (state, hostname.status.clone(), message, hostname.checked_at)
                            }
                            None => (State::WaitingDns, DomainStatus::Pending, None, None),
                        };
                    let active = status == State::Active;
                    let (certificate, certificate_message) =
                        observed.certificate(environment.id, route.id, active);
                    let (reachable, reachable_message) = observed
                        .probes
                        .get(&route.id)
                        .filter(|_| active)
                        .map_or((None, None), |(reachable, message)| {
                            (Some(*reachable), message.clone())
                        });
                    RouteStatus {
                        route,
                        status,
                        dns_status,
                        message,
                        checked_at,
                        certificate,
                        certificate_message,
                        reachable,
                        reachable_message,
                    }
                })
                .collect(),
        })
        .collect())
}

#[cfg(test)]
pub(crate) mod tests {
    use sea_orm::{ActiveValue::Set, DbBackend, Statement};
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        database::{
            self,
            entity::{application_deployment_operation as operation, application_release},
        },
        exposure::domains::tests::insert_cluster,
    };

    pub(crate) const HTTP: &str = "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d";
    const DNS: &str = "b2c3d4e5-f6a7-4b8c-9d0e-1f2a3b4c5d6e";
    const WEB: &str = "6a0e5d1c-2b3f-4c8d-9e7a-1f2b3c4d5e6f";

    pub(crate) fn route(hostname: &str, path: &str) -> Value {
        json!({"id": Uuid::new_v4(), "endpointId": HTTP, "hostname": hostname, "path": path})
    }

    /// An application with a TCP and a UDP endpoint and one environment per
    /// `(environment, cluster, routes)`.
    pub(crate) fn configuration(environments: &[(Uuid, Uuid, Value)]) -> Value {
        json!({
            "name": "Hôtel Vaulnaire", "description": "",
            "components": [{"id": WEB, "name": "web", "kind": "service",
                "image": "docker.io/library/nginx:1.27", "replicas": 1}],
            "environments": environments.iter().map(|(id, cluster, routes)| json!({
                "id": id, "name": "Production", "clusterId": cluster, "namespace": "",
                "overrides": {}, "routes": routes
            })).collect::<Vec<_>>(),
            "network": {"endpoints": [
                {"id": HTTP, "name": "http", "componentId": WEB, "port": 8080, "protocol": "tcp"},
                {"id": DNS, "name": "dns", "componentId": WEB, "port": 53, "protocol": "udp"}
            ], "connections": []}
        })
    }

    fn validated(routes: Value) -> anyhow::Result<Result<Configuration, Error>> {
        let mut config: Configuration =
            serde_json::from_value(configuration(&[(Uuid::new_v4(), Uuid::new_v4(), routes)]))?;
        Ok(config.validate().map(|()| config))
    }

    fn message(result: Result<Configuration, Error>) -> String {
        match result {
            Ok(_) => "accepted".to_owned(),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn a_route_needs_a_tcp_endpoint_of_the_application() -> anyhow::Result<()> {
        let mut udp = route("app.hotel-vaulnaire.example", "/");
        udp["endpointId"] = json!(DNS);
        let mut foreign = route("app.hotel-vaulnaire.example", "/");
        foreign["endpointId"] = json!(Uuid::new_v4());
        for routes in [json!([udp]), json!([foreign])] {
            assert_eq!(
                message(validated(routes)?),
                "A route needs a TCP endpoint of this application"
            );
        }
        Ok(())
    }

    #[test]
    fn an_environment_has_at_most_32_routes() -> anyhow::Result<()> {
        let routes = |count: usize| {
            Value::Array(
                (0..count)
                    .map(|index| route(&format!("app-{index}.hotel-vaulnaire.example"), "/"))
                    .collect(),
            )
        };
        validated(routes(32))??;
        assert_eq!(
            message(validated(routes(33))?),
            "An environment can define at most 32 routes"
        );
        Ok(())
    }

    #[test]
    fn a_hostname_and_path_pair_is_unique() -> anyhow::Result<()> {
        assert_eq!(
            message(validated(json!([
                route("app.hotel-vaulnaire.example", "/"),
                route("App.Hotel-Vaulnaire.example", "")
            ]))?),
            "Each hostname and path pair must be unique in an environment"
        );
        let config = validated(json!([
            route("App.Hotel-Vaulnaire.example", ""),
            route("app.hotel-vaulnaire.example", "/api")
        ]))??;
        let routes = &config.environments[0].routes;
        assert_eq!(
            (routes[0].hostname.as_str(), routes[0].path.as_str()),
            ("app.hotel-vaulnaire.example", "/")
        );
        assert_eq!(routes[1].path, "/api");
        for (hostname, path, expected) in [
            (
                "*.hotel-vaulnaire.example",
                "/",
                "Enter a hostname such as app.example.com",
            ),
            (
                "app.hotel-vaulnaire.example",
                "api",
                "Enter a path such as /api",
            ),
        ] {
            assert_eq!(
                message(validated(json!([route(hostname, path)]))?),
                expected
            );
        }
        Ok(())
    }

    #[test]
    fn a_hostname_belongs_to_one_environment_of_the_application() -> anyhow::Result<()> {
        let mut config: Configuration = serde_json::from_value(configuration(&[
            (
                Uuid::new_v4(),
                Uuid::new_v4(),
                json!([route("app.hotel-vaulnaire.example", "/")]),
            ),
            (
                Uuid::new_v4(),
                Uuid::new_v4(),
                json!([route("app.hotel-vaulnaire.example", "/api")]),
            ),
        ]))?;
        assert_eq!(
            config.validate().map_err(|error| error.to_string()),
            Err("A hostname belongs to one environment only".to_owned())
        );
        Ok(())
    }

    #[test]
    fn routes_join_the_deployment_identity_only_when_present() -> anyhow::Result<()> {
        let environment = Uuid::new_v4();
        let cluster = Uuid::new_v4();
        let identity = |routes: Value| -> anyhow::Result<Option<Value>> {
            let config: Configuration =
                serde_json::from_value(configuration(&[(environment, cluster, routes)]))?;
            Ok(super::super::deployment::reconciliation::effective(
                &config,
                environment,
            ))
        };
        let without = identity(json!([]))?.expect("environment exists");
        assert_eq!(without.as_array().map(Vec::len), Some(5));
        let with = identity(json!([route("app.hotel-vaulnaire.example", "/")]))?;
        assert_ne!(Some(without), with);
        Ok(())
    }

    pub(crate) async fn insert_author(db: &impl ConnectionTrait) -> Result<(), sea_orm::DbErr> {
        db.execute_unprepared(
            "INSERT INTO user (id, name, email, emailVerified, createdAt, updatedAt)
             VALUES ('author', 'Author', 'author@example.test', 1, CURRENT_TIMESTAMP,
                CURRENT_TIMESTAMP)",
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn insert_domain(
        db: &impl ConnectionTrait,
        name: &str,
        cluster: Uuid,
        status: &str,
    ) -> Result<Uuid, sea_orm::DbErr> {
        let id = Uuid::new_v4();
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO domains (id, name, cluster_id, status, created_at)
             VALUES (?, ?, ?, ?, CURRENT_TIMESTAMP)",
            [id.into(), name.into(), cluster.into(), status.into()],
        ))
        .await?;
        Ok(id)
    }

    /// Saves `configuration` as application `id`, creating it when `generation`
    /// is `None`.
    pub(crate) async fn save(
        db: &DatabaseConnection,
        id: Uuid,
        generation: Option<i32>,
        configuration: &Value,
    ) -> anyhow::Result<Result<i32, Error>> {
        let transaction = crate::database::begin_write(db).await?;
        let saved = super::super::save(
            &transaction,
            id,
            generation,
            "author".to_owned(),
            serde_json::from_value(configuration.clone())?,
            Some("dash.hotel-vaulnaire.example"),
        )
        .await;
        match saved {
            Ok(revision) => {
                transaction.commit().await?;
                Ok(Ok(revision.number))
            }
            Err(error) => Ok(Err(error)),
        }
    }

    pub(crate) async fn hostname(
        db: &impl ConnectionTrait,
        name: &str,
    ) -> Result<Option<public_hostname::Model>, sea_orm::DbErr> {
        public_hostname::Entity::find_by_id(name).one(db).await
    }

    fn refused(saved: Result<i32, Error>) -> String {
        match saved {
            Ok(number) => format!("saved revision {number}"),
            Err(error) => error.to_string(),
        }
    }

    async fn setup() -> anyhow::Result<(tempfile::TempDir, DatabaseConnection, Uuid, Uuid)> {
        let directory = tempfile::tempdir()?;
        let db = database::open(&directory.path().join("k1ss.db")).await?;
        insert_author(&db).await?;
        let cluster = insert_cluster(&db).await?;
        let other = insert_cluster(&db).await?;
        Ok((directory, db, cluster, other))
    }

    #[tokio::test]
    async fn a_hostname_under_a_domain_needs_it_verified_on_this_cluster() -> anyhow::Result<()> {
        let (_directory, db, cluster, other) = setup().await?;
        insert_domain(&db, "pending.example", cluster, "pending").await?;
        insert_domain(&db, "elsewhere.example", other, "verified").await?;
        let verified = insert_domain(&db, "hotel-vaulnaire.example", cluster, "verified").await?;
        // A more specific domain decides, whatever its parent says.
        insert_domain(&db, "shop.hotel-vaulnaire.example", cluster, "pending").await?;
        insert_domain(&db, "auberge.example", other, "verified").await?;
        let specific =
            insert_domain(&db, "marnegrise.auberge.example", cluster, "verified").await?;

        let environment = Uuid::new_v4();
        let with = |hostname: &str| {
            configuration(&[(environment, cluster, json!([route(hostname, "/")]))])
        };
        for hostname in [
            "app.pending.example",
            "app.elsewhere.example",
            "elsewhere.example",
            "a.shop.hotel-vaulnaire.example",
            "app.auberge.example",
        ] {
            assert_eq!(
                refused(save(&db, Uuid::new_v4(), None, &with(hostname)).await?),
                "Use a verified domain of this cluster",
                "{hostname}"
            );
        }
        assert_eq!(
            refused(
                save(
                    &db,
                    Uuid::new_v4(),
                    None,
                    &with("Dash.Hotel-Vaulnaire.example")
                )
                .await?
            ),
            "This hostname belongs to the controller"
        );
        assert!(
            public_hostname::Entity::find().all(&db).await?.is_empty(),
            "a refused save reserves nothing"
        );

        let application = Uuid::new_v4();
        let routes = json!([
            route("app.hotel-vaulnaire.example", "/"),
            route("app.hotel-vaulnaire.example", "/api"),
            route("www.marnegrise.auberge.example", "/"),
            route("booking.brumelonde.example", "/")
        ]);
        save(
            &db,
            application,
            None,
            &configuration(&[(environment, cluster, routes)]),
        )
        .await??;
        let rows = public_hostname::Entity::find().all(&db).await?;
        assert_eq!(rows.len(), 3);
        let app = hostname(&db, "app.hotel-vaulnaire.example")
            .await?
            .expect("reserved");
        assert_eq!(
            (app.domain_id, app.environment_id),
            (Some(verified), environment)
        );
        let www = hostname(&db, "www.marnegrise.auberge.example")
            .await?
            .expect("reserved");
        assert_eq!(www.domain_id, Some(specific));
        let custom = hostname(&db, "booking.brumelonde.example")
            .await?
            .expect("reserved");
        assert_eq!(
            (
                custom.domain_id,
                custom.status,
                custom.message,
                custom.checked_at
            ),
            (None, DomainStatus::Pending, None, None)
        );
        assert_eq!(custom.application_id, application);
        Ok(())
    }

    #[tokio::test]
    async fn a_hostname_keeps_its_check_until_it_leaves_its_environment() -> anyhow::Result<()> {
        let (_directory, db, cluster, _) = setup().await?;
        let (application, production, staging) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut config = configuration(&[
            (
                production,
                cluster,
                json!([route("app.brumelonde.example", "/")]),
            ),
            (
                staging,
                cluster,
                json!([route("staging.brumelonde.example", "/")]),
            ),
        ]);
        save(&db, application, None, &config).await??;
        db.execute_unprepared("UPDATE public_hostnames SET status = 'verified'")
            .await?;

        // Another route on the same hostname keeps the verified check.
        config["environments"][0]["routes"]
            .as_array_mut()
            .expect("routes")
            .push(route("app.brumelonde.example", "/api"));
        config["name"] = json!("Hôtel Brumelonde & Spa");
        save(&db, application, Some(1), &config).await??;
        let app = hostname(&db, "app.brumelonde.example")
            .await?
            .expect("kept");
        assert_eq!(app.status, DomainStatus::Verified);

        // Moving a hostname to another environment starts a new check;
        // removing a route releases its hostname.
        config["environments"][0]["routes"] = json!([]);
        config["environments"][1]["routes"] = json!([route("app.brumelonde.example", "/")]);
        save(&db, application, Some(2), &config).await??;
        let app = hostname(&db, "app.brumelonde.example")
            .await?
            .expect("moved");
        assert_eq!(
            (app.environment_id, app.status),
            (staging, DomainStatus::Pending)
        );
        assert!(hostname(&db, "staging.brumelonde.example").await?.is_none());

        // An environment and an application take their hostnames with them.
        config["environments"] = json!([config["environments"][0].clone()]);
        config["environments"][0]["routes"] = json!([route("www.brumelonde.example", "/")]);
        save(&db, application, Some(3), &config).await??;
        assert!(hostname(&db, "app.brumelonde.example").await?.is_none());
        assert!(hostname(&db, "www.brumelonde.example").await?.is_some());
        let transaction = crate::database::begin_write(&db).await?;
        super::super::delete(&transaction, application, 4).await?;
        transaction.commit().await?;
        assert!(public_hostname::Entity::find().all(&db).await?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn a_hostname_belongs_to_one_application() -> anyhow::Result<()> {
        let (_directory, db, cluster, _) = setup().await?;
        let with = |hostname: &str| {
            configuration(&[(Uuid::new_v4(), cluster, json!([route(hostname, "/")]))])
        };
        let first = Uuid::new_v4();
        save(&db, first, None, &with("app.brumelonde.example")).await??;
        assert_eq!(
            refused(save(&db, Uuid::new_v4(), None, &with("App.Brumelonde.example")).await?),
            "Hostname is already used"
        );
        let owner = hostname(&db, "app.brumelonde.example")
            .await?
            .expect("kept");
        assert_eq!(owner.application_id, first);
        Ok(())
    }

    /// Records a succeeded deployment of the environment's current revision.
    pub(crate) async fn deployed(
        db: &DatabaseConnection,
        application: Uuid,
        environment: Uuid,
    ) -> anyhow::Result<()> {
        let time = super::super::deployment::now();
        let plan = json!({
            "environment": environment, "namespace": "brumelonde", "workloads": [],
            "network": {"endpoints": [
                {"id": HTTP, "name": "http", "componentId": WEB, "port": 8080, "protocol": "tcp"}
            ], "connections": []}
        })
        .to_string();
        let release = Uuid::new_v4();
        application_release::ActiveModel {
            id: Set(release),
            environment_id: Set(environment),
            application_id: Set(application),
            revision: Set(1),
            plan: Set(plan.clone()),
            created_at: Set(time),
        }
        .insert(db)
        .await?;
        operation::ActiveModel {
            id: Set(Uuid::new_v4()),
            environment_id: Set(environment),
            application_id: Set(application),
            revision: Set(1),
            release_id: Set(Some(release)),
            plan: Set(plan),
            phase: Set("succeeded".into()),
            error: Set(None),
            created_at: Set(time),
            updated_at: Set(time),
        }
        .insert(db)
        .await?;
        Ok(())
    }

    #[test]
    fn a_verified_name_in_error_stays_active_for_an_hour() {
        let now = super::super::deployment::now();
        let ago = |minutes: i64| Some(now - chrono_minutes(minutes));
        let hostname = |status, verified_at| public_hostname::Model {
            hostname: "booking.brumelonde.example".to_owned(),
            application_id: Uuid::nil(),
            environment_id: Uuid::nil(),
            domain_id: None,
            status,
            message: None,
            checked_at: None,
            verified_at,
        };
        let domain = |status, verified_at| domain::Model {
            id: Uuid::nil(),
            name: "brumelonde.example".to_owned(),
            cluster_id: Uuid::nil(),
            status,
            message: None,
            checked_at: None,
            verified_at,
            created_at: now,
        };
        let verified = hostname(DomainStatus::Verified, ago(0));
        assert!(is_active(&verified, None, now));
        assert!(is_active(
            &hostname(DomainStatus::Error, ago(59)),
            None,
            now
        ));
        assert!(!is_active(
            &hostname(DomainStatus::Error, ago(61)),
            None,
            now
        ));
        assert!(!is_active(&hostname(DomainStatus::Error, None), None, now));
        assert!(!is_active(
            &hostname(DomainStatus::Pending, None),
            None,
            now
        ));
        assert!(is_active(
            &verified,
            Some(&domain(DomainStatus::Error, ago(30))),
            now
        ));
        assert!(!is_active(
            &verified,
            Some(&domain(DomainStatus::Error, ago(90))),
            now
        ));
        assert!(!is_active(
            &verified,
            Some(&domain(DomainStatus::Pending, None)),
            now
        ));
    }

    fn chrono_minutes(minutes: i64) -> std::time::Duration {
        std::time::Duration::from_secs(minutes.unsigned_abs() * 60)
    }

    #[tokio::test]
    async fn active_keeps_the_verified_routes_only() -> anyhow::Result<()> {
        let (_directory, db, cluster, _) = setup().await?;
        insert_domain(&db, "brumelonde.example", cluster, "verified").await?;
        let (application, environment) = (Uuid::new_v4(), Uuid::new_v4());
        let routes = json!([
            route("app.brumelonde.example", "/"),
            route("app.brumelonde.example", "/api"),
            route("www.brumelonde.example", "/"),
            route("booking.vaulnaire.example", "/")
        ]);
        save(
            &db,
            application,
            None,
            &configuration(&[(environment, cluster, routes)]),
        )
        .await??;
        assert!(active(&db, environment).await?.is_empty());

        db.execute_unprepared(
            "UPDATE public_hostnames SET status = 'verified'
             WHERE hostname IN ('app.brumelonde.example', 'booking.vaulnaire.example')",
        )
        .await?;
        db.execute_unprepared(
            "UPDATE public_hostnames SET status = 'error' WHERE hostname = 'www.brumelonde.example'",
        )
        .await?;
        let routes = active(&db, environment).await?;
        assert_eq!(
            routes
                .iter()
                .map(|item| (item.route.hostname.as_str(), item.route.path.as_str()))
                .collect::<Vec<_>>(),
            [
                ("app.brumelonde.example", "/"),
                ("app.brumelonde.example", "/api"),
                ("booking.vaulnaire.example", "/")
            ]
        );
        let http: Uuid = HTTP.parse()?;
        assert_eq!(
            (routes[0].port, routes[0].service.clone()),
            (8080, format!("endpoint-{}", http.simple()))
        );

        // A domain that fails its check takes its hostnames down with it.
        db.execute_unprepared("UPDATE domains SET status = 'error'")
            .await?;
        assert_eq!(
            active(&db, environment)
                .await?
                .iter()
                .map(|item| item.route.hostname.as_str())
                .collect::<Vec<_>>(),
            ["booking.vaulnaire.example"]
        );
        assert!(active(&db, Uuid::new_v4()).await?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn statuses_carry_the_certificate_and_the_probe_of_active_routes() -> anyhow::Result<()> {
        let (_directory, db, cluster, _) = setup().await?;
        let (application, environment) = (Uuid::new_v4(), Uuid::new_v4());
        let (issued, failed, waiting) = (
            route("www.hotel-vaulnaire.example", "/"),
            route("booking.hotel-vaulnaire.example", "/"),
            route("spa.hotel-vaulnaire.example", "/"),
        );
        save(
            &db,
            application,
            None,
            &configuration(&[(
                environment,
                cluster,
                json!([issued.clone(), failed.clone(), waiting.clone()]),
            )]),
        )
        .await??;
        db.execute_unprepared(
            "UPDATE public_hostnames SET status = 'verified'
             WHERE hostname IN ('www.hotel-vaulnaire.example', 'booking.hotel-vaulnaire.example')",
        )
        .await?;
        let namespace = application_environment::Entity::find_by_id(environment)
            .one(&db)
            .await?
            .expect("environment")
            .namespace;
        let id = |route: &Value| -> anyhow::Result<Uuid> {
            Ok(serde_json::from_value(route["id"].clone())?)
        };
        let certificates = json!([
            {"namespace": namespace, "name": format!("{}-tls", ingress_name(id(&issued)?)),
                "ready": true},
            {"namespace": namespace, "name": format!("{}-tls", ingress_name(id(&failed)?)),
                "ready": false, "failed": true, "message": "The ACME order failed"},
            {"namespace": "elsewhere", "name": format!("{}-tls", ingress_name(id(&waiting)?)),
                "ready": true}
        ]);
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE clusters SET certificates = ? WHERE id = ?",
            [certificates.to_string().into(), cluster.into()],
        ))
        .await?;
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO public_route_probes (route_id, environment_id, reachable, message, checked_at)
             VALUES (?, ?, 0, 'TLS handshake failed', CURRENT_TIMESTAMP)",
            [id(&failed)?.into(), environment.into()],
        ))
        .await?;

        let listed = serde_json::to_value(statuses(&db, application).await?)?;
        let by_host = |host: &str| {
            listed[0]["routes"]
                .as_array()
                .and_then(|routes| routes.iter().find(|route| route["hostname"] == host))
                .cloned()
                .expect("listed")
        };
        let www = by_host("www.hotel-vaulnaire.example");
        assert_eq!(
            (&www["status"], &www["certificate"], &www["reachable"]),
            (&json!("active"), &json!("issued"), &Value::Null)
        );
        let booking = by_host("booking.hotel-vaulnaire.example");
        assert_eq!(booking["certificate"], "failed");
        assert_eq!(booking["certificateMessage"], "The ACME order failed");
        assert_eq!(booking["reachable"], false);
        assert_eq!(booking["reachableMessage"], "TLS handshake failed");
        let spa = by_host("spa.hotel-vaulnaire.example");
        assert_eq!(spa["status"], "waitingDns");
        assert_eq!(
            spa["certificate"],
            Value::Null,
            "another namespace's certificate"
        );
        Ok(())
    }
}
