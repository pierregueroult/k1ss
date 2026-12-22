use sea_orm::entity::prelude::*;

use super::domain::DomainStatus;

/// A hostname served by a public route of one environment, with its own DNS
/// check. `domain_id` is the most specific declared domain that holds it, or
/// none for a custom hostname.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "public_hostnames")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub hostname: String,
    pub application_id: Uuid,
    pub environment_id: Uuid,
    pub domain_id: Option<Uuid>,
    pub status: DomainStatus,
    /// Why the hostname is not verified, or why the last check failed.
    pub message: Option<String>,
    pub checked_at: Option<DateTimeUtc>,
    /// When the name last passed its DNS check.
    pub verified_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::domain::Entity",
        from = "Column::DomainId",
        to = "super::domain::Column::Id"
    )]
    Domain,
}

impl Related<super::domain::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Domain.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
