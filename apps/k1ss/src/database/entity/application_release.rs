use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "application_releases")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub environment_id: Uuid,
    pub application_id: Uuid,
    pub revision: i32,
    pub plan: String,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::application_environment::Entity",
        from = "Column::EnvironmentId",
        to = "super::application_environment::Column::Id"
    )]
    Environment,
    #[sea_orm(
        belongs_to = "super::application_revision::Entity",
        from = "(Column::ApplicationId, Column::Revision)",
        to = "(super::application_revision::Column::ApplicationId, super::application_revision::Column::Number)"
    )]
    Revision,
}

impl Related<super::application_environment::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Environment.def()
    }
}

impl Related<super::application_revision::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Revision.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
