//! The limits every build runs under, kept in the single `build_settings` row.

use std::{ops::RangeInclusive, time::Duration};

use sea_orm::{ActiveValue::Set, ConnectionTrait, DbErr, EntityTrait};
use serde::{Deserialize, Serialize};

use crate::database::entity::build_settings as row;

const MAX_SOURCE_MIB: RangeInclusive<i64> = 16..=8192;
const TIMEOUT_MINUTES: RangeInclusive<i64> = 1..=240;
const CONCURRENCY: RangeInclusive<i64> = 1..=8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Settings {
    pub(crate) max_source_mib: i32,
    pub(crate) timeout_minutes: i32,
    pub(crate) concurrency: i32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_source_mib: 1024,
            timeout_minutes: 30,
            concurrency: 2,
        }
    }
}

impl Settings {
    pub(crate) fn max_source_bytes(self) -> u64 {
        u64::try_from(self.max_source_mib).unwrap_or(0) * 1024 * 1024
    }

    pub(crate) fn timeout(self) -> Duration {
        Duration::from_secs(u64::try_from(self.timeout_minutes).unwrap_or(1) * 60)
    }

    pub(crate) fn concurrency(self) -> usize {
        usize::try_from(self.concurrency).unwrap_or(1).max(1)
    }
}

impl From<row::Model> for Settings {
    fn from(model: row::Model) -> Self {
        Self {
            max_source_mib: model.max_source_mib,
            timeout_minutes: model.timeout_minutes,
            concurrency: model.concurrency,
        }
    }
}

/// A partial change; a missing field keeps its value.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Change {
    pub(crate) max_source_mib: Option<i64>,
    pub(crate) timeout_minutes: Option<i64>,
    pub(crate) concurrency: Option<i64>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SettingsError {
    #[error("{0}")]
    OutOfRange(&'static str),
    #[error(transparent)]
    Database(#[from] DbErr),
}

/// The current limits, or the defaults when the row is missing.
pub(crate) async fn load(db: &impl ConnectionTrait) -> Result<Settings, DbErr> {
    Ok(row::Entity::find_by_id(1)
        .one(db)
        .await?
        .map(Settings::from)
        .unwrap_or_default())
}

pub(crate) async fn update(
    db: &impl ConnectionTrait,
    change: Change,
) -> Result<Settings, SettingsError> {
    let current = load(db).await?;
    let next = Settings {
        max_source_mib: bounded(
            change.max_source_mib,
            current.max_source_mib,
            MAX_SOURCE_MIB,
            "The source archive limit must be between 16 and 8192 MiB",
        )?,
        timeout_minutes: bounded(
            change.timeout_minutes,
            current.timeout_minutes,
            TIMEOUT_MINUTES,
            "The build timeout must be between 1 and 240 minutes",
        )?,
        concurrency: bounded(
            change.concurrency,
            current.concurrency,
            CONCURRENCY,
            "The build concurrency must be between 1 and 8",
        )?,
    };
    row::Entity::insert(row::ActiveModel {
        id: Set(1),
        max_source_mib: Set(next.max_source_mib),
        timeout_minutes: Set(next.timeout_minutes),
        concurrency: Set(next.concurrency),
    })
    .on_conflict(
        sea_orm::sea_query::OnConflict::column(row::Column::Id)
            .update_columns([
                row::Column::MaxSourceMib,
                row::Column::TimeoutMinutes,
                row::Column::Concurrency,
            ])
            .to_owned(),
    )
    .exec(db)
    .await?;
    Ok(next)
}

fn bounded(
    value: Option<i64>,
    current: i32,
    range: RangeInclusive<i64>,
    message: &'static str,
) -> Result<i32, SettingsError> {
    match value {
        None => Ok(current),
        Some(value) if range.contains(&value) => {
            i32::try_from(value).map_err(|_| SettingsError::OutOfRange(message))
        }
        Some(_) => Err(SettingsError::OutOfRange(message)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database;

    #[tokio::test]
    async fn build_settings_reject_out_of_range_values() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let db = database::open(&directory.path().join("k1ss.db")).await?;
        assert_eq!(load(&db).await?, Settings::default());
        for change in [
            Change {
                max_source_mib: Some(15),
                ..Change::default()
            },
            Change {
                max_source_mib: Some(8193),
                ..Change::default()
            },
            Change {
                timeout_minutes: Some(0),
                ..Change::default()
            },
            Change {
                timeout_minutes: Some(241),
                ..Change::default()
            },
            Change {
                concurrency: Some(0),
                ..Change::default()
            },
            Change {
                concurrency: Some(9),
                ..Change::default()
            },
        ] {
            assert!(matches!(
                update(&db, change).await,
                Err(SettingsError::OutOfRange(_))
            ));
        }
        assert_eq!(load(&db).await?, Settings::default());
        let saved = update(
            &db,
            Change {
                concurrency: Some(8),
                max_source_mib: Some(16),
                ..Change::default()
            },
        )
        .await?;
        assert_eq!(
            saved,
            Settings {
                max_source_mib: 16,
                timeout_minutes: 30,
                concurrency: 8
            }
        );
        assert_eq!(load(&db).await?, saved);
        Ok(())
    }
}
