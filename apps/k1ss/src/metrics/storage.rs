use anyhow::Result;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    Statement, prelude::DateTimeUtc,
};
use serde::Serialize;
use uuid::Uuid;

use super::{INTERVAL, Sample};
use crate::database::entity::metric_sample;

const RETENTION_SECONDS: i64 = 7 * 24 * 60 * 60;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecordedSample {
    recorded_at: i64,
    sample: Sample,
}

pub(super) async fn record(
    database: &DatabaseConnection,
    slot: u16,
    sample: &Sample,
) -> Result<()> {
    let seconds = timestamp();
    let interval = INTERVAL.as_secs() as i64;
    let payload = serde_json::to_string(sample)?;
    database
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO metric_samples (node_id, recorded_at, sample)
         SELECT nodes.id, ?, ? FROM node_network JOIN nodes ON nodes.id = node_network.node_id
         WHERE address_slot = ? AND revoked_at IS NULL
         ON CONFLICT (node_id, recorded_at) DO NOTHING",
            [
                (seconds - seconds % interval).into(),
                payload.into(),
                slot.into(),
            ],
        ))
        .await?;
    Ok(())
}

pub(super) async fn prune(database: &DatabaseConnection) -> Result<()> {
    metric_sample::Entity::delete_many()
        .filter(metric_sample::Column::RecordedAt.lt(timestamp() - RETENTION_SECONDS))
        .exec(database)
        .await?;
    Ok(())
}

pub(crate) async fn history(
    database: &DatabaseConnection,
    node: Uuid,
    seconds: i64,
) -> Result<Vec<RecordedSample>> {
    let bucket = (seconds / 240).max(INTERVAL.as_secs() as i64);
    let cutoff = timestamp() - seconds;
    let rows = database
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT recorded_at, sample FROM metric_samples
         WHERE node_id = ? AND recorded_at IN (
             SELECT MAX(recorded_at) FROM metric_samples
             WHERE node_id = ? AND recorded_at >= ? GROUP BY recorded_at / ?
         ) ORDER BY recorded_at",
            [node.into(), node.into(), cutoff.into(), bucket.into()],
        ))
        .await?;
    rows.into_iter()
        .map(|row| {
            let json: String = row.try_get_by_index(1)?;
            Ok(RecordedSample {
                recorded_at: row.try_get_by_index(0)?,
                sample: serde_json::from_str(&json)?,
            })
        })
        .collect()
}

fn timestamp() -> i64 {
    DateTimeUtc::from(std::time::SystemTime::now()).timestamp()
}

#[cfg(test)]
mod tests {
    use sea_orm::{ActiveValue::Set, EntityTrait, PaginatorTrait};

    use super::*;
    use crate::{
        database::entity::{node, site},
        metrics::SystemInfo,
    };

    #[tokio::test]
    async fn history_is_owned_by_the_enrolled_node_and_expires() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let database = crate::database::open(&directory.path().join("k1ss.db")).await?;
        let node_id = Uuid::new_v4();
        let site = site::Entity::find()
            .one(&database)
            .await?
            .expect("default site");
        let now = DateTimeUtc::from(std::time::SystemTime::now());
        node::Entity::insert(node::ActiveModel {
            id: Set(node_id),
            site_id: Set(site.id),
            name: Set("Test Agent".to_owned()),
            hostname: Set("test-agent".to_owned()),
            status: Set(node::NodeStatus::Pending),
            created_at: Set(now),
            updated_at: Set(now),
            revoked_at: Set(None),
            ..Default::default()
        })
        .exec(&database)
        .await?;
        database.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO node_network (node_id, public_key, address_slot) VALUES (?, zeroblob(32), 2)",
            [node_id.into()],
        )).await?;
        let sample = Sample {
            cpu_percent: Some(12.5),
            memory_used: 40,
            memory_total: 100,
            disks: Vec::new(),
            temperatures: Vec::new(),
            network: Vec::new(),
            wireguard: None,
            uptime_seconds: Some(3600),
            load: Some([0.1, 0.2, 0.3]),
            system: SystemInfo {
                hostname: None,
                os: None,
                kernel: None,
                architecture: "aarch64".to_owned(),
                cpu_model: None,
                logical_cpus: 2,
            },
        };

        record(&database, 3, &sample).await?;
        assert_eq!(metric_sample::Entity::find().count(&database).await?, 0);
        record(&database, 2, &sample).await?;
        let history = history(&database, node_id, 3600).await?;
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].sample.cpu_percent, Some(12.5));

        let archived = timestamp() - RETENTION_SECONDS - 60;
        let mut node: node::ActiveModel = node::Entity::find_by_id(node_id)
            .one(&database)
            .await?
            .expect("enrolled node")
            .into();
        node.revoked_at = Set(Some(now));
        use sea_orm::ActiveModelTrait;
        node.update(&database).await?;
        metric_sample::Entity::delete_many().exec(&database).await?;
        record(&database, 2, &sample).await?;
        assert_eq!(metric_sample::Entity::find().count(&database).await?, 0);

        metric_sample::Entity::insert(metric_sample::ActiveModel {
            node_id: Set(node_id),
            recorded_at: Set(archived),
            sample: Set(serde_json::to_string(&sample)?),
        })
        .exec(&database)
        .await?;
        assert_eq!(metric_sample::Entity::find().count(&database).await?, 1);
        prune(&database).await?;
        assert_eq!(metric_sample::Entity::find().count(&database).await?, 0);
        Ok(())
    }
}
