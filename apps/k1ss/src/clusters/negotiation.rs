use std::sync::Arc;

use anyhow::{Result, ensure};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement};
use serde::{Deserialize, Serialize};

use super::state::{Answer, Hello};

const MAX_VERSION: usize = 64;
/// The architectures k1ss publishes releases for, as `uname -m` names them.
const ARCHITECTURES: [&str; 2] = ["x86_64", "aarch64"];

/// A release the controller can hand to an Agent: its binary's size and
/// SHA-256 sum.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Offer {
    pub(crate) version: String,
    pub(crate) sha256: String,
    pub(crate) size: u64,
}

type Lookup = dyn Fn(&str, &str) -> Result<Option<Offer>> + Send + Sync;

/// Finds the release of a version for an architecture. `None` lets the Agent
/// go on with its own binary.
#[derive(Clone)]
pub(crate) struct Releases(Arc<Lookup>);

impl Releases {
    /// No release is ever available, as long as the controller keeps no
    /// release cache.
    pub(crate) fn unavailable() -> Self {
        Self(Arc::new(|_, _| Ok(None)))
    }

    #[cfg(test)]
    pub(crate) fn with(
        lookup: impl Fn(&str, &str) -> Result<Option<Offer>> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(lookup))
    }

    fn release_for(&self, version: &str, architecture: &str) -> Result<Option<Offer>> {
        (self.0)(version, architecture)
    }
}

/// How a machine's k1ss version stands against the controller's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub(crate) enum UpdateState {
    UpToDate,
    Updating,
    NoRelease { reason: String },
    Failed { reason: String },
}

/// An update state with the controller version it was computed against: a
/// state recorded under another controller version is stale.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Recorded {
    pub(crate) controller: String,
    #[serde(flatten)]
    pub(crate) state: UpdateState,
}

/// Refuses a `Hello` whose fields could not name a release: they are stored
/// and shown as they are.
pub(super) fn validate(hello: &Hello) -> Result<()> {
    ensure!(
        valid_version(&hello.version),
        "The Agent announced an invalid version"
    );
    ensure!(
        ARCHITECTURES.contains(&hello.architecture.as_str()),
        "The Agent announced an unsupported architecture"
    );
    Ok(())
}

fn valid_version(value: &str) -> bool {
    (1..=MAX_VERSION).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".+-_".contains(&byte))
}

/// The answer to an Agent and the state to record for its machine. A version
/// that differs either way is offered the controller's release.
pub(super) fn negotiate(
    hello: &Hello,
    controller: &str,
    releases: &Releases,
) -> (Answer, UpdateState) {
    if hello.version == controller {
        return (Answer::Proceed, UpdateState::UpToDate);
    }
    match releases.release_for(controller, &hello.architecture) {
        Ok(Some(offer)) => (
            Answer::Update {
                version: offer.version,
                sha256: offer.sha256,
                size: offer.size,
            },
            UpdateState::Updating,
        ),
        Ok(None) => (
            Answer::Proceed,
            UpdateState::NoRelease {
                reason: format!("no release of {controller} is available"),
            },
        ),
        Err(error) => {
            eprintln!("The release of k1ss {controller} could not be found: {error:#}");
            (
                Answer::Proceed,
                UpdateState::NoRelease {
                    reason: format!("the release of {controller} could not be found"),
                },
            )
        }
    }
}

/// Records what the Agent of a slot announced and the state computed against
/// the `controller` version, writing only on a change so that a poll every
/// few seconds costs no write.
pub(super) async fn record(
    database: &impl ConnectionTrait,
    slot: u16,
    hello: &Hello,
    recorded: &Recorded,
) -> Result<bool, DbErr> {
    let state =
        serde_json::to_string(recorded).map_err(|error| DbErr::Custom(error.to_string()))?;
    let result = database
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE nodes SET agent_version = ?1, agent_architecture = ?2, update_state = ?3
             WHERE id = (SELECT node_id FROM node_network WHERE address_slot = ?4)
               AND revoked_at IS NULL
               AND (agent_version IS NOT ?1 OR agent_architecture IS NOT ?2 OR update_state IS NOT ?3)",
            [
                hello.version.as_str().into(),
                hello.architecture.as_str().into(),
                state.into(),
                slot.into(),
            ],
        ))
        .await?;
    Ok(result.rows_affected() > 0)
}

#[cfg(test)]
pub(super) mod testing {
    use anyhow::Result;
    use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, FromQueryResult, Statement};

    #[derive(FromQueryResult)]
    pub(in crate::clusters) struct Machine {
        pub(in crate::clusters) agent_version: Option<String>,
        pub(in crate::clusters) agent_architecture: Option<String>,
        pub(in crate::clusters) update_state: Option<String>,
        pub(in crate::clusters) updated_at: String,
    }

    /// Inserts a machine holding the WireGuard address of `slot`.
    pub(in crate::clusters) async fn seed_machine(
        database: &DatabaseConnection,
        slot: u16,
        name: &str,
    ) -> Result<()> {
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO nodes (id, site_id, name, hostname, status, created_at, updated_at)
                 SELECT ?, id, ?, 'host', 'pending', '2026-12-01', '2026-12-01' FROM sites",
                [uuid::Uuid::new_v4().into(), name.into()],
            ))
            .await?;
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO node_network (node_id, public_key, address_slot)
                 SELECT id, randomblob(32), ? FROM nodes WHERE name = ?",
                [slot.into(), name.into()],
            ))
            .await?;
        Ok(())
    }

    pub(in crate::clusters) async fn machine(
        database: &DatabaseConnection,
        name: &str,
    ) -> Result<Machine> {
        let row = database
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "SELECT agent_version, agent_architecture, update_state, updated_at FROM nodes WHERE name = ?",
                [name.into()],
            ))
            .await?
            .expect("machine");
        Ok(Machine::from_query_result(&row, "")?)
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{machine, seed_machine};
    use super::*;

    fn hello(version: &str, architecture: &str) -> Hello {
        Hello {
            version: version.to_owned(),
            architecture: architecture.to_owned(),
        }
    }

    fn offering() -> Releases {
        Releases::with(|version, architecture| {
            Ok(Some(Offer {
                version: version.to_owned(),
                sha256: format!("{architecture}-sum"),
                size: 42,
            }))
        })
    }

    #[test]
    fn matching_version_proceeds() {
        let (answer, state) = negotiate(&hello("0.1.0", "x86_64"), "0.1.0", &offering());
        assert_eq!(answer, Answer::Proceed);
        assert_eq!(state, UpdateState::UpToDate);
    }

    #[test]
    fn newer_agent_is_offered_the_controller_version() {
        let (answer, state) = negotiate(&hello("0.2.0", "aarch64"), "0.1.0", &offering());
        assert_eq!(
            answer,
            Answer::Update {
                version: "0.1.0".to_owned(),
                sha256: "aarch64-sum".to_owned(),
                size: 42,
            }
        );
        assert_eq!(state, UpdateState::Updating);
    }

    #[test]
    fn older_agent_is_offered_the_controller_version() {
        let (answer, _) = negotiate(&hello("0.0.9", "x86_64"), "0.1.0", &offering());
        assert!(matches!(answer, Answer::Update { version, .. } if version == "0.1.0"));
    }

    #[test]
    fn missing_release_lets_the_agent_proceed() {
        let (answer, state) =
            negotiate(&hello("0.2.0", "x86_64"), "0.1.0", &Releases::unavailable());
        assert_eq!(answer, Answer::Proceed);
        assert_eq!(
            state,
            UpdateState::NoRelease {
                reason: "no release of 0.1.0 is available".to_owned()
            }
        );

        let failing = Releases::with(|_, _| anyhow::bail!("the release server is down"));
        let (answer, state) = negotiate(&hello("0.2.0", "x86_64"), "0.1.0", &failing);
        assert_eq!(answer, Answer::Proceed);
        assert!(matches!(state, UpdateState::NoRelease { .. }));
    }

    #[test]
    fn hello_accepts_unknown_fields() -> Result<()> {
        let hello: Hello = serde_json::from_str(
            r#"{"version":"0.3.0","architecture":"x86_64","kernel":"6.8","features":["fetch"]}"#,
        )?;
        assert_eq!(hello.version, "0.3.0");
        assert_eq!(hello.architecture, "x86_64");
        Ok(())
    }

    #[test]
    fn hello_fields_are_bounded() {
        assert!(validate(&hello("0.1.0+build.7-rc_1", "x86_64")).is_ok());
        assert!(validate(&hello("0.1.0", "aarch64")).is_ok());
        assert!(validate(&hello("", "x86_64")).is_err());
        assert!(validate(&hello("0.1.0", "")).is_err());
        assert!(validate(&hello("0.1.0", "riscv64")).is_err());
        assert!(validate(&hello("0.1.0", "X86_64")).is_err());
        assert!(validate(&hello("0.1.0", "x86_64 ")).is_err());
        assert!(validate(&hello(&"1".repeat(65), "x86_64")).is_err());
        assert!(validate(&hello(&"1".repeat(64), "x86_64")).is_ok());
        assert!(validate(&hello("0.1.0 ", "x86_64")).is_err());
        assert!(validate(&hello("0.1.0", "x86/64")).is_err());
        assert!(validate(&hello("0.1.0", "<b>arm</b>")).is_err());
        assert!(validate(&hello("0.1.é", "x86_64")).is_err());
    }

    fn at(controller: &str, state: UpdateState) -> Recorded {
        Recorded {
            controller: controller.to_owned(),
            state,
        }
    }

    #[test]
    fn recorded_state_keeps_its_controller_version() -> Result<()> {
        let recorded = at(
            "0.1.0",
            UpdateState::Failed {
                reason: "the checksum did not match".to_owned(),
            },
        );
        let json = serde_json::to_value(&recorded)?;
        assert_eq!(
            json,
            serde_json::json!({"controller": "0.1.0", "state": "failed", "reason": "the checksum did not match"})
        );
        assert_eq!(serde_json::from_value::<Recorded>(json)?, recorded);
        Ok(())
    }

    #[test]
    fn update_states_serialize_for_the_dashboard() -> Result<()> {
        assert_eq!(
            serde_json::to_value(UpdateState::UpToDate)?,
            serde_json::json!({"state": "upToDate"})
        );
        assert_eq!(
            serde_json::to_value(UpdateState::NoRelease {
                reason: "no release of 0.1.0 is available".to_owned()
            })?,
            serde_json::json!({"state": "noRelease", "reason": "no release of 0.1.0 is available"})
        );
        Ok(())
    }

    #[tokio::test]
    async fn hello_is_recorded_on_the_machine_of_its_slot() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let database = crate::database::open(&directory.path().join("k1ss.db")).await?;
        seed_machine(&database, 1, "Hôtel Brumelonde & Spa").await?;
        seed_machine(&database, 2, "Auberge de Marnegrise").await?;
        let state = at(
            "0.1.0",
            UpdateState::NoRelease {
                reason: "no release of 0.1.0 is available".to_owned(),
            },
        );
        assert!(record(&database, 2, &hello("0.2.0", "aarch64"), &state).await?);

        let agent = machine(&database, "Auberge de Marnegrise").await?;
        assert_eq!(agent.agent_version.as_deref(), Some("0.2.0"));
        assert_eq!(agent.agent_architecture.as_deref(), Some("aarch64"));
        let stored: Recorded =
            serde_json::from_str(agent.update_state.as_deref().unwrap_or_default())?;
        assert_eq!(stored, state);
        assert_eq!(agent.updated_at, "2026-12-01");

        let controller = machine(&database, "Hôtel Brumelonde & Spa").await?;
        assert!(controller.agent_version.is_none());
        let up_to_date = at("0.1.0", UpdateState::UpToDate);
        record(&database, 1, &hello("0.1.0", "x86_64"), &up_to_date).await?;
        let controller = machine(&database, "Hôtel Brumelonde & Spa").await?;
        assert_eq!(controller.agent_version.as_deref(), Some("0.1.0"));

        // An unchanged Hello leaves the row alone.
        assert!(!record(&database, 2, &hello("0.2.0", "aarch64"), &state).await?);
        assert!(record(&database, 2, &hello("0.1.0", "aarch64"), &up_to_date).await?);
        // The same state computed under another controller version is a change.
        assert!(
            record(
                &database,
                2,
                &hello("0.1.0", "aarch64"),
                &at("0.2.0", UpdateState::UpToDate)
            )
            .await?
        );
        Ok(())
    }
}
