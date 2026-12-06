use std::collections::{BTreeMap, HashSet};

use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Configuration, Error};
use crate::database::entity::{application, application_revision};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Layout {
    generation: i32,
    positions: BTreeMap<String, Position>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Position {
    x: f64,
    y: f64,
}

pub(crate) async fn read(db: &impl ConnectionTrait, id: Uuid) -> Result<Layout, Error> {
    let model = application::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    Ok(Layout {
        generation: model.layout_generation,
        positions: serde_json::from_str(&model.layout)?,
    })
}

pub(crate) async fn save(
    db: &DatabaseTransaction,
    id: Uuid,
    layout: Layout,
) -> Result<Layout, Error> {
    let model = application::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    if model.layout_generation != layout.generation {
        return Err(Error::Conflict("The layout changed. Reload before saving."));
    }
    let snapshot = application_revision::Entity::find_by_id((id, model.generation))
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    let config: Configuration = serde_json::from_str(&snapshot.snapshot)?;
    let resources = config
        .components
        .iter()
        .map(|item| format!("component-{}", item.id))
        .chain(
            config
                .volumes
                .iter()
                .map(|item| format!("volume-{}", item.id)),
        )
        .chain(
            config
                .network
                .endpoints
                .iter()
                .map(|item| format!("endpoint-{}", item.id)),
        )
        .collect::<HashSet<_>>();
    if layout.positions.iter().any(|(id, position)| {
        !resources.contains(id)
            || !(-100_000.0..=100_000.0).contains(&position.x)
            || !(-100_000.0..=100_000.0).contains(&position.y)
    }) {
        return Err(Error::Invalid(
            "Layout positions must reference current resources and fit the canvas",
        ));
    }
    let generation = model
        .layout_generation
        .checked_add(1)
        .ok_or(Error::Conflict("Layout revision limit reached"))?;
    let result = application::Entity::update_many()
        .set(application::ActiveModel {
            layout: Set(serde_json::to_string(&layout.positions)?),
            layout_generation: Set(generation),
            ..Default::default()
        })
        .filter(application::Column::Id.eq(id))
        .filter(application::Column::LayoutGeneration.eq(layout.generation))
        .exec(db)
        .await?;
    if result.rows_affected == 0 {
        return Err(Error::Conflict("The layout changed. Reload before saving."));
    }
    Ok(Layout {
        generation,
        positions: layout.positions,
    })
}
