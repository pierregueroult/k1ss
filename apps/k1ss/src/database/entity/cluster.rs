use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "clusters")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub name: String,
    pub network_slot: i32,
    pub version: String,
    pub deletion_mode: Option<String>,
    pub inventory: Option<String>,
    pub observed_at: Option<i64>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::worker_removal::Entity")]
    WorkerRemoval,
    #[sea_orm(has_many = "super::cluster_node::Entity")]
    Node,
    #[sea_orm(has_many = "super::namespace_operation::Entity")]
    NamespaceOperation,
}

impl Related<super::cluster_node::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Node.def()
    }
}

impl Related<super::namespace_operation::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::NamespaceOperation.def()
    }
}

impl Related<super::worker_removal::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::WorkerRemoval.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
