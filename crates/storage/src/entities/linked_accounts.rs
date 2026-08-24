use sea_orm::entity::prelude::*;

/// One per (user, service). Tokens are encrypted at rest and never exposed
/// via `api-types` DTOs.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "linked_accounts")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: Uuid,
    /// CHECK (service IN ('youtube','twitch')).
    pub service: String,
    pub external_account_id: String,
    pub display_name: String,
    /// AES-GCM (or similar) encrypted at rest.
    pub access_token_enc: Vec<u8>,
    pub refresh_token_enc: Vec<u8>,
    pub token_expires_at: Option<TimeDateTimeWithTimeZone>,
    /// Space-separated OAuth scopes.
    pub scopes: String,
    pub linked_at: TimeDateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::users::Entity",
        from = "Column::UserId",
        to = "super::users::Column::Id",
        on_delete = "Cascade"
    )]
    User,
}

impl Related<super::users::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::User.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
