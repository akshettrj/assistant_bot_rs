use sea_orm_migration::prelude::*;

/// The media module's panels: the file being worked on and its recipe, as
/// JSON, so that a panel's buttons, which only carry the session's id,
/// survive restarts.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(MediaSessions::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(MediaSessions::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(MediaSessions::ChatId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(ColumnDef::new(MediaSessions::MessageId).integer().null())
                    .col(
                        ColumnDef::new(MediaSessions::OwnerId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(ColumnDef::new(MediaSessions::Json).text().not_null())
                    .col(
                        ColumnDef::new(MediaSessions::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaSessions::ExpiresAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(MediaSessions::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum MediaSessions {
    Table,
    Id,
    ChatId,
    MessageId,
    OwnerId,
    Json,
    CreatedAt,
    ExpiresAt,
}
