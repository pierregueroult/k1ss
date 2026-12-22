//! DNS checks of the domains and of the route hostnames: every 10 minutes, at
//! creation and on demand. After each check the public routes of every
//! environment are brought in line with the active ones
//! ([`routes::converge`]); the periodic run then probes every active route
//! over HTTPS.

use std::time::{Duration, SystemTime};

use anyhow::Result;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DbBackend, EntityTrait, IntoActiveModel, QueryFilter, QueryOrder, Statement,
    prelude::DateTimeUtc,
};
use tokio::{task::JoinHandle, time::MissedTickBehavior};
use uuid::Uuid;

use super::{
    dns::{Addresses, Lookup, Resolver, Verdict, judge},
    domains,
    probe::{self, Prober},
};
use crate::{
    applications::routes,
    database::entity::{
        application_environment,
        domain::{self, DomainStatus},
        public_hostname,
    },
};

const PERIOD: Duration = Duration::from_secs(10 * 60);

/// Checks every domain and hostname now, then every 10 minutes.
pub(crate) fn spawn(
    database: DatabaseConnection,
    resolver: Resolver,
    prober: impl Prober + Send + Sync + 'static,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(PERIOD);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            if let Err(error) = run_once(&database, &resolver, &prober).await {
                eprintln!("Failed to check the domains: {error:#}");
            }
        }
    })
}

/// Checks every domain, then every route hostname, one after the other; a
/// failure on one does not stop the others. Then converges the routes and
/// probes the active ones.
pub(crate) async fn run_once(
    database: &DatabaseConnection,
    resolver: &impl Lookup,
    prober: &impl Prober,
) -> Result<()> {
    let all = domain::Entity::find()
        .order_by_asc(domain::Column::Name)
        .all(database)
        .await?;
    for domain in all {
        let name = domain.name.clone();
        if let Err(error) = check(database, resolver, domain).await {
            eprintln!("Failed to check the domain {name}: {error:#}");
        }
    }
    let hostnames = public_hostname::Entity::find()
        .order_by_asc(public_hostname::Column::Hostname)
        .all(database)
        .await?;
    for hostname in hostnames {
        let name = hostname.hostname.clone();
        if let Err(error) = check_hostname(database, resolver, hostname).await {
            eprintln!("Failed to check the hostname {name}: {error:#}");
        }
    }
    routes::converge(database).await?;
    probe_routes(database, resolver, prober).await
}

/// Checks one domain and returns it as saved, or `None` when it does not
/// exist.
pub(crate) async fn check_domain(
    database: &DatabaseConnection,
    resolver: &impl Lookup,
    id: Uuid,
) -> Result<Option<domain::Model>> {
    let checked = match domain::Entity::find_by_id(id).one(database).await? {
        Some(domain) => check(database, resolver, domain).await?,
        None => return Ok(None),
    };
    routes::converge(database).await?;
    Ok(checked)
}

/// Checks the hostnames of the application that were never checked: those
/// its last save added, then converges the routes, so that a route the save
/// removed is taken down at once.
pub(crate) async fn check_new_hostnames(
    database: &DatabaseConnection,
    resolver: &impl Lookup,
    application: Uuid,
) -> Result<()> {
    let hostnames = public_hostname::Entity::find()
        .filter(public_hostname::Column::ApplicationId.eq(application))
        .filter(public_hostname::Column::CheckedAt.is_null())
        .order_by_asc(public_hostname::Column::Hostname)
        .all(database)
        .await?;
    for hostname in hostnames {
        check_hostname(database, resolver, hostname).await?;
    }
    routes::converge(database).await?;
    Ok(())
}

/// Probes every active route over HTTPS, one after the other and outside of
/// any transaction, saves the outcomes and forgets the routes that are no
/// longer active.
async fn probe_routes(
    database: &DatabaseConnection,
    resolver: &impl Lookup,
    prober: &impl Prober,
) -> Result<()> {
    let sets = routes::active_sets(database).await?;
    let mut probed = Vec::new();
    for (environment, active) in &sets {
        for item in active {
            let path = if item.route.path.is_empty() {
                "/"
            } else {
                item.route.path.as_str()
            };
            let outcome = probe::reach(resolver, prober, &item.route.hostname, path).await;
            let (reachable, message) = match outcome {
                Ok(()) => (true, None),
                Err(error) => (false, Some(truncate(&format!("{error:#}")))),
            };
            database
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO public_route_probes
                        (route_id, environment_id, reachable, message, checked_at)
                     VALUES (?, ?, ?, ?, ?)
                     ON CONFLICT (route_id) DO UPDATE SET environment_id = excluded.environment_id,
                        reachable = excluded.reachable, message = excluded.message,
                        checked_at = excluded.checked_at",
                    [
                        item.route.id.into(),
                        (*environment).into(),
                        reachable.into(),
                        message.into(),
                        DateTimeUtc::from(SystemTime::now()).into(),
                    ],
                ))
                .await?;
            probed.push(item.route.id);
        }
    }
    let stale = database
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT route_id FROM public_route_probes",
        ))
        .await?
        .iter()
        .map(|row| row.try_get_by_index::<Uuid>(0))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|route| !probed.contains(route));
    for route in stale {
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "DELETE FROM public_route_probes WHERE route_id = ?",
                [route.into()],
            ))
            .await?;
    }
    Ok(())
}

/// Keeps a probe message short enough for the API.
fn truncate(message: &str) -> String {
    message.chars().take(240).collect()
}

enum Outcome {
    Judged(Verdict),
    /// The resolver failed (SERVFAIL, timeout, network): not a verdict.
    Failed(String),
}

/// Looks `name` up, unless the cluster has no public entry to compare with.
async fn resolve(resolver: &impl Lookup, expected: &Addresses, name: &str) -> Outcome {
    if expected.ipv4.is_empty() && expected.ipv6.is_empty() {
        return Outcome::Judged(Verdict::NoPublicEntry);
    }
    match resolver.lookup(name).await {
        Ok(found) => Outcome::Judged(judge(&found, expected)),
        Err(error) => Outcome::Failed(format!("{error:#}")),
    }
}

/// The status and message to save for `name`. A resolver failure keeps a
/// verified status and its message; any other status keeps its value with the
/// failure as message.
fn decide(
    outcome: Outcome,
    name: &str,
    status: &DomainStatus,
    message: Option<String>,
) -> (DomainStatus, Option<String>) {
    match outcome {
        Outcome::Judged(verdict) => judged(name, verdict),
        Outcome::Failed(_) if *status == DomainStatus::Verified => {
            (DomainStatus::Verified, message)
        }
        Outcome::Failed(reason) => (status.clone(), Some(format!("DNS check failed: {reason}"))),
    }
}

/// Resolves outside any transaction, then saves the outcome on the domain as
/// it is now, unless it was deleted meanwhile.
async fn check(
    database: &DatabaseConnection,
    resolver: &impl Lookup,
    domain: domain::Model,
) -> Result<Option<domain::Model>> {
    let expected = domains::expected_addresses(database, domain.cluster_id).await?;
    let name = domains::check_name(&domain.name);
    let outcome = resolve(resolver, &expected, &name).await;

    let transaction = crate::database::begin_write(database).await?;
    let Some(current) = domain::Entity::find_by_id(domain.id)
        .one(&transaction)
        .await?
    else {
        return Ok(None);
    };
    let (status, message) = decide(outcome, &name, &current.status, current.message.clone());
    let mut model = current.into_active_model();
    model.status = Set(status);
    model.message = Set(message);
    model.checked_at = Set(Some(DateTimeUtc::from(SystemTime::now())));
    let saved = model.update(&transaction).await?;
    transaction.commit().await?;
    Ok(Some(saved))
}

/// Checks a route hostname against the public entries of its environment's
/// cluster, like a domain, and saves the outcome unless the hostname was
/// released or moved to another environment meanwhile.
async fn check_hostname(
    database: &DatabaseConnection,
    resolver: &impl Lookup,
    hostname: public_hostname::Model,
) -> Result<()> {
    let Some(environment) = application_environment::Entity::find_by_id(hostname.environment_id)
        .one(database)
        .await?
    else {
        return Ok(());
    };
    let expected = domains::expected_addresses(database, environment.cluster_id).await?;
    let outcome = resolve(resolver, &expected, &hostname.hostname).await;

    let transaction = crate::database::begin_write(database).await?;
    let Some(current) = public_hostname::Entity::find_by_id(hostname.hostname)
        .one(&transaction)
        .await?
        .filter(|current| current.environment_id == hostname.environment_id)
    else {
        return Ok(());
    };
    let (status, message) = decide(
        outcome,
        &current.hostname,
        &current.status,
        current.message.clone(),
    );
    let mut model = current.into_active_model();
    model.status = Set(status);
    model.message = Set(message);
    model.checked_at = Set(Some(DateTimeUtc::from(SystemTime::now())));
    model.update(&transaction).await?;
    transaction.commit().await?;
    Ok(())
}

/// `name` is the name that was looked up.
fn judged(name: &str, verdict: Verdict) -> (DomainStatus, Option<String>) {
    let message = match verdict {
        Verdict::Verified => return (DomainStatus::Verified, None),
        Verdict::Missing => format!("No address found for {name}"),
        Verdict::Unexpected(addresses) => format!(
            "{} is not a public entry of this cluster",
            addresses
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Verdict::NoPublicEntry => "This cluster has no public entry".to_owned(),
    };
    (DomainStatus::Error, Some(message))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    use super::*;
    use crate::{
        database,
        exposure::{
            dns::Addresses,
            domains::tests::{insert_cluster, insert_node},
        },
    };

    /// Reaches every route, or none, and records what it was asked.
    #[derive(Default)]
    struct FakeProber {
        down: Mutex<Option<String>>,
        asked: Mutex<Vec<(std::net::IpAddr, String, String)>>,
    }

    impl Prober for FakeProber {
        async fn probe(&self, address: std::net::IpAddr, hostname: &str, path: &str) -> Result<()> {
            self.asked
                .lock()
                .unwrap()
                .push((address, hostname.to_owned(), path.to_owned()));
            match self.down.lock().unwrap().clone() {
                Some(reason) => Err(anyhow::Error::msg(reason)),
                None => Ok(()),
            }
        }
    }

    /// Answers every lookup with the configured addresses, or fails with the
    /// configured reason, and records the names asked for.
    #[derive(Default)]
    struct FakeResolver {
        answer: Mutex<Option<Result<Addresses, String>>>,
        asked: Mutex<Vec<String>>,
    }

    impl FakeResolver {
        fn answer(&self, answer: Result<&[&str], &str>) {
            let answer = answer
                .map(|ips| Addresses {
                    ipv4: ips.iter().filter_map(|ip| ip.parse().ok()).collect(),
                    ipv6: ips.iter().filter_map(|ip| ip.parse().ok()).collect(),
                })
                .map_err(str::to_owned);
            *self.answer.lock().unwrap() = Some(answer);
        }
    }

    impl Lookup for FakeResolver {
        async fn lookup(&self, name: &str) -> Result<Addresses> {
            self.asked.lock().unwrap().push(name.to_owned());
            self.answer
                .lock()
                .unwrap()
                .clone()
                .expect("an answer is configured")
                .map_err(anyhow::Error::msg)
        }
    }

    async fn insert_domain(
        database: &DatabaseConnection,
        name: &str,
        cluster: Uuid,
    ) -> Result<Uuid> {
        let id = Uuid::new_v4();
        domain::ActiveModel {
            id: Set(id),
            name: Set(name.to_owned()),
            cluster_id: Set(cluster),
            status: Set(DomainStatus::Pending),
            message: Set(None),
            checked_at: Set(None),
            created_at: Set(DateTimeUtc::from(SystemTime::now())),
        }
        .insert(database)
        .await?;
        Ok(id)
    }

    async fn state(
        database: &DatabaseConnection,
        id: Uuid,
    ) -> Result<(DomainStatus, Option<String>)> {
        let domain = domain::Entity::find_by_id(id)
            .one(database)
            .await?
            .expect("domain exists");
        Ok((domain.status, domain.message))
    }

    async fn age_the_check(database: &DatabaseConnection, id: Uuid) -> Result<()> {
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE domains SET checked_at = '2000-01-01T00:00:00Z' WHERE id = ?",
                [id.into()],
            ))
            .await?;
        Ok(())
    }

    async fn checked_at(database: &DatabaseConnection, id: Uuid) -> Result<DateTimeUtc> {
        Ok(domain::Entity::find_by_id(id)
            .one(database)
            .await?
            .and_then(|domain| domain.checked_at)
            .expect("checked"))
    }

    /// An application with one route on `booking.brumelonde.example`,
    /// deployed once before the route existed.
    struct Deployed {
        _directory: tempfile::TempDir,
        database: DatabaseConnection,
        application: Uuid,
        environment: Uuid,
    }

    async fn deployed_with_a_route() -> Result<Deployed> {
        use serde_json::json;

        use crate::applications::routes::tests::{
            configuration, deployed, insert_author, route, save,
        };

        let directory = tempfile::tempdir()?;
        let database = database::open(&directory.path().join("k1ss.db")).await?;
        insert_author(&database).await?;
        let cluster = insert_cluster(&database).await?;
        insert_node(&database, cluster, true, Some("203.0.113.10"), None).await?;
        let (application, environment) = (Uuid::new_v4(), Uuid::new_v4());
        let routes = json!([route("booking.brumelonde.example", "/")]);
        save(
            &database,
            application,
            None,
            &configuration(&[(environment, cluster, routes)]),
        )
        .await??;
        deployed(&database, application, environment).await?;
        Ok(Deployed {
            _directory: directory,
            database,
            application,
            environment,
        })
    }

    impl Deployed {
        async fn operations(
            &self,
        ) -> Result<Vec<crate::database::entity::application_deployment_operation::Model>> {
            use crate::database::entity::application_deployment_operation as operation;
            Ok(operation::Entity::find()
                .filter(operation::Column::EnvironmentId.eq(self.environment))
                .order_by_asc(operation::Column::CreatedAt)
                .all(&self.database)
                .await?)
        }

        /// What the Agent poll does when it sends the Apply job of the last
        /// operation: records the routes active now.
        async fn send_routes(&self) -> Result<()> {
            let active = routes::active(&self.database, self.environment).await?;
            let last = self.operations().await?.pop().expect("an operation");
            self.database
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE application_deployment_operations SET public_routes = ? WHERE id = ?",
                    [serde_json::to_string(&active)?.into(), last.id.into()],
                ))
                .await?;
            Ok(())
        }

        async fn finish(&self, phase: &str) -> Result<()> {
            self.database
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE application_deployment_operations SET phase = ?",
                    [phase.into()],
                ))
                .await?;
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_hostname_that_becomes_active_redeploys_its_environment() -> Result<()> {
        use crate::applications::routes::tests::hostname;

        let app = deployed_with_a_route().await?;
        let database = &app.database;
        let state = || async {
            let saved = hostname(database, "booking.brumelonde.example")
                .await?
                .expect("reserved");
            anyhow::Ok((saved.status, saved.message))
        };
        let resolver = FakeResolver::default();
        let prober = FakeProber::default();

        // The save checks its new hostname: still elsewhere, nothing to do.
        resolver.answer(Ok(&["198.51.100.7"]));
        check_new_hostnames(database, &resolver, app.application).await?;
        assert_eq!(
            state().await?,
            (
                DomainStatus::Error,
                Some("198.51.100.7 is not a public entry of this cluster".to_owned())
            )
        );
        assert_eq!(
            *resolver.asked.lock().unwrap(),
            ["booking.brumelonde.example"]
        );
        check_new_hostnames(database, &resolver, app.application).await?;
        assert_eq!(resolver.asked.lock().unwrap().len(), 1, "checked once");
        assert_eq!(app.operations().await?.len(), 1);

        resolver.answer(Ok(&["203.0.113.10"]));
        run_once(database, &resolver, &prober).await?;
        assert_eq!(state().await?, (DomainStatus::Verified, None));
        let all = app.operations().await?;
        assert_eq!(all.len(), 2, "the route became active");
        assert_eq!(all[1].phase, "applying");
        assert_eq!(all[1].release_id, all[0].release_id);

        app.send_routes().await?;
        app.finish("succeeded").await?;
        prober.asked.lock().unwrap().clear();
        run_once(database, &resolver, &prober).await?;
        assert_eq!(app.operations().await?.len(), 2, "nothing changed");
        assert_eq!(
            *prober.asked.lock().unwrap(),
            [(
                "203.0.113.10".parse()?,
                "booking.brumelonde.example".to_owned(),
                "/".to_owned()
            )],
            "only the active route is probed, once per run"
        );

        resolver.answer(Ok(&["198.51.100.7"]));
        run_once(database, &resolver, &prober).await?;
        assert_eq!(app.operations().await?.len(), 3, "the route went down");
        Ok(())
    }

    #[tokio::test]
    async fn a_save_that_removes_a_route_takes_it_down_at_once() -> Result<()> {
        use crate::applications::routes::tests::{configuration, save};

        let app = deployed_with_a_route().await?;
        let database = &app.database;
        let resolver = FakeResolver::default();
        resolver.answer(Ok(&["203.0.113.10"]));
        run_once(database, &resolver, &FakeProber::default()).await?;
        app.send_routes().await?;
        app.finish("succeeded").await?;
        assert_eq!(app.operations().await?.len(), 2);

        let cluster =
            crate::database::entity::application_environment::Entity::find_by_id(app.environment)
                .one(database)
                .await?
                .expect("environment")
                .cluster_id;
        save(
            database,
            app.application,
            Some(1),
            &configuration(&[(app.environment, cluster, serde_json::json!([]))]),
        )
        .await??;
        check_new_hostnames(database, &resolver, app.application).await?;
        assert_eq!(app.operations().await?.len(), 3, "redeployed without it");
        Ok(())
    }

    #[tokio::test]
    async fn a_route_that_becomes_active_during_a_deployment_is_served_after_it() -> Result<()> {
        use crate::applications::deployment;

        let app = deployed_with_a_route().await?;
        let database = &app.database;
        // The first deployment is still being verified.
        app.finish("verifying").await?;
        let resolver = FakeResolver::default();
        resolver.answer(Ok(&["203.0.113.10"]));
        run_once(database, &resolver, &FakeProber::default()).await?;
        assert_eq!(app.operations().await?.len(), 1, "never two at once");

        let running = app.operations().await?.remove(0);
        let report: deployment::Report = serde_json::from_value(serde_json::json!({
            "id": running.id, "phase": "verify", "outcome": "Ready"
        }))?;
        let transaction = database::begin_write(database).await?;
        let cluster =
            crate::database::entity::application_environment::Entity::find_by_id(app.environment)
                .one(&transaction)
                .await?
                .expect("environment")
                .cluster_id;
        deployment::poll(&transaction, cluster, Some(report)).await?;
        transaction.commit().await?;
        let all = app.operations().await?;
        assert_eq!(all[0].phase, "succeeded");
        assert_eq!(all.len(), 2, "redeployed as soon as it ended");
        assert_eq!(all[1].phase, "applying");
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_route_redeploy_is_retried_at_the_next_run() -> Result<()> {
        let app = deployed_with_a_route().await?;
        let database = &app.database;
        let resolver = FakeResolver::default();
        let prober = FakeProber::default();
        resolver.answer(Ok(&["203.0.113.10"]));
        run_once(database, &resolver, &prober).await?;
        assert_eq!(app.operations().await?.len(), 2);

        // The Agent was sent the route, but Kubernetes rejected the apply.
        app.send_routes().await?;
        app.finish("failed").await?;
        run_once(database, &resolver, &prober).await?;
        let all = app.operations().await?;
        assert_eq!(all.len(), 3, "retried");
        assert_eq!(all[2].phase, "applying");

        app.send_routes().await?;
        app.finish("succeeded").await?;
        run_once(database, &resolver, &prober).await?;
        assert_eq!(app.operations().await?.len(), 3, "served at last");
        Ok(())
    }

    #[tokio::test]
    async fn probes_are_saved_and_forgotten_with_their_route() -> Result<()> {
        let app = deployed_with_a_route().await?;
        let database = &app.database;
        let resolver = FakeResolver::default();
        let prober = FakeProber::default();
        let probes = || async {
            let rows = database
                .query_all_raw(Statement::from_string(
                    DbBackend::Sqlite,
                    "SELECT reachable, message FROM public_route_probes",
                ))
                .await?;
            rows.iter()
                .map(|row| {
                    Ok((
                        row.try_get_by_index::<bool>(0)?,
                        row.try_get_by_index::<Option<String>>(1)?,
                    ))
                })
                .collect::<Result<Vec<_>>>()
        };

        resolver.answer(Ok(&["203.0.113.10"]));
        *prober.down.lock().unwrap() = Some("TLS handshake failed".to_owned());
        run_once(database, &resolver, &prober).await?;
        assert_eq!(
            probes().await?,
            [(false, Some("TLS handshake failed".to_owned()))]
        );

        *prober.down.lock().unwrap() = None;
        run_once(database, &resolver, &prober).await?;
        assert_eq!(probes().await?, [(true, None)]);

        resolver.answer(Ok(&["198.51.100.7"]));
        run_once(database, &resolver, &prober).await?;
        assert!(
            probes().await?.is_empty(),
            "an inactive route is not probed"
        );
        Ok(())
    }

    #[tokio::test]
    async fn run_once_judges_the_check_name_against_the_gateways() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let database = database::open(&directory.path().join("k1ss.db")).await?;
        let cluster = insert_cluster(&database).await?;
        insert_node(&database, cluster, true, Some("203.0.113.10"), None).await?;
        let domain = insert_domain(&database, "hotel-vaulnaire.example", cluster).await?;
        let resolver = FakeResolver::default();

        resolver.answer(Ok(&["203.0.113.10"]));
        run_once(&database, &resolver, &FakeProber::default()).await?;
        assert_eq!(
            state(&database, domain).await?,
            (DomainStatus::Verified, None)
        );
        assert_eq!(
            *resolver.asked.lock().unwrap(),
            ["k1ss-check.hotel-vaulnaire.example"]
        );

        resolver.answer(Ok(&["203.0.113.10", "198.51.100.7"]));
        run_once(&database, &resolver, &FakeProber::default()).await?;
        assert_eq!(
            state(&database, domain).await?,
            (
                DomainStatus::Error,
                Some("198.51.100.7 is not a public entry of this cluster".to_owned())
            )
        );

        resolver.answer(Ok(&[]));
        run_once(&database, &resolver, &FakeProber::default()).await?;
        assert_eq!(
            state(&database, domain).await?,
            (
                DomainStatus::Error,
                Some("No address found for k1ss-check.hotel-vaulnaire.example".to_owned())
            )
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_resolver_failure_is_not_a_verdict() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let database = database::open(&directory.path().join("k1ss.db")).await?;
        let cluster = insert_cluster(&database).await?;
        insert_node(&database, cluster, true, Some("203.0.113.10"), None).await?;
        let domain = insert_domain(&database, "hotel-vaulnaire.example", cluster).await?;
        let resolver = FakeResolver::default();

        resolver.answer(Err("SERVFAIL"));
        let saved = check_domain(&database, &resolver, domain)
            .await?
            .expect("domain exists");
        assert_eq!(
            (saved.status, saved.message),
            (
                DomainStatus::Pending,
                Some("DNS check failed: SERVFAIL".to_owned())
            )
        );
        assert!(saved.checked_at.is_some());

        resolver.answer(Ok(&["203.0.113.10"]));
        check_domain(&database, &resolver, domain).await?;
        age_the_check(&database, domain).await?;
        let before = checked_at(&database, domain).await?;
        resolver.answer(Err("timed out"));
        check_domain(&database, &resolver, domain).await?;
        assert_eq!(
            state(&database, domain).await?,
            (DomainStatus::Verified, None)
        );
        assert!(checked_at(&database, domain).await? > before);

        resolver.answer(Ok(&["198.51.100.7"]));
        check_domain(&database, &resolver, domain).await?;
        resolver.answer(Err("SERVFAIL"));
        check_domain(&database, &resolver, domain).await?;
        assert_eq!(
            state(&database, domain).await?,
            (
                DomainStatus::Error,
                Some("DNS check failed: SERVFAIL".to_owned())
            )
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_cluster_without_gateway_has_no_public_entry() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let database = database::open(&directory.path().join("k1ss.db")).await?;
        let cluster = insert_cluster(&database).await?;
        insert_node(&database, cluster, false, Some("203.0.113.10"), None).await?;
        let domain = insert_domain(&database, "auberge-de-marnegrise.example", cluster).await?;
        let resolver = FakeResolver::default();

        let saved = check_domain(&database, &resolver, domain)
            .await?
            .expect("domain exists");
        assert_eq!(
            (saved.status, saved.message),
            (
                DomainStatus::Error,
                Some("This cluster has no public entry".to_owned())
            )
        );
        assert!(resolver.asked.lock().unwrap().is_empty());
        assert!(
            check_domain(&database, &resolver, Uuid::new_v4())
                .await?
                .is_none()
        );
        Ok(())
    }
}
