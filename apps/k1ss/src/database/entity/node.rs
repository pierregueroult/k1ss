use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum)]
#[sea_orm(rs_type = "String", db_type = "Text")]
pub enum NodeStatus {
    #[sea_orm(string_value = "pending")]
    Pending,
    #[sea_orm(string_value = "online")]
    Online,
    #[sea_orm(string_value = "offline")]
    Offline,
}

#[derive(Clone, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[sea_orm(rs_type = "String", db_type = "Text")]
pub enum ApplicationPlacement {
    #[sea_orm(string_value = "auto")]
    Auto,
    #[sea_orm(string_value = "allow")]
    Allow,
}

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "nodes")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub site_id: Uuid,
    pub name: String,
    pub hostname: String,
    pub status: NodeStatus,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
    pub revoked_at: Option<DateTimeUtc>,
    pub observed_ipv4: Option<String>,
    pub observed_ipv6: Option<String>,
    pub ipv4_override: Option<String>,
    pub ipv6_override: Option<String>,
    pub application_placement: ApplicationPlacement,
    pub agent_version: Option<String>,
    pub agent_architecture: Option<String>,
    pub update_state: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::worker_removal::Entity")]
    WorkerRemoval,
    #[sea_orm(
        belongs_to = "super::site::Entity",
        from = "Column::SiteId",
        to = "super::site::Column::Id",
        on_delete = "Restrict"
    )]
    Site,
    #[sea_orm(has_many = "super::node_role::Entity")]
    NodeRole,
    #[sea_orm(has_many = "super::metric_sample::Entity")]
    MetricSample,
    #[sea_orm(has_one = "super::cluster_node::Entity")]
    ClusterNode,
}

impl Related<super::site::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Site.def()
    }
}

impl Related<super::node_role::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::NodeRole.def()
    }
}

impl Related<super::metric_sample::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MetricSample.def()
    }
}

impl Related<super::cluster_node::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ClusterNode.def()
    }
}

impl Related<super::worker_removal::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::WorkerRemoval.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
