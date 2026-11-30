use sea_orm_migration::prelude::*;

/// The deliveries module: orders being tracked from delivery links, and the
/// providers' logged-in accounts.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(DeliveryOrders::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(DeliveryOrders::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(DeliveryOrders::Provider).text().not_null())
                    .col(ColumnDef::new(DeliveryOrders::OrderRef).text().not_null())
                    .col(
                        ColumnDef::new(DeliveryOrders::ChatId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(ColumnDef::new(DeliveryOrders::MessageId).integer().null())
                    .col(
                        ColumnDef::new(DeliveryOrders::CardIsPhoto)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(ColumnDef::new(DeliveryOrders::MapKey).text().null())
                    .col(
                        ColumnDef::new(DeliveryOrders::MapUpdatedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(DeliveryOrders::LocationMessageId)
                            .integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(DeliveryOrders::RequestedBy)
                            .big_integer()
                            .not_null(),
                    )
                    .col(ColumnDef::new(DeliveryOrders::Status).text().null())
                    .col(ColumnDef::new(DeliveryOrders::Snapshot).text().null())
                    .col(
                        ColumnDef::new(DeliveryOrders::NextPollAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(DeliveryOrders::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(DeliveryOrders::FinishedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(DeliveryAccounts::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(DeliveryAccounts::Provider)
                            .text()
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(DeliveryAccounts::AccessToken)
                            .text()
                            .not_null(),
                    )
                    .col(ColumnDef::new(DeliveryAccounts::RefreshToken).text().null())
                    .col(
                        ColumnDef::new(DeliveryAccounts::DeviceUuid)
                            .text()
                            .not_null(),
                    )
                    .col(ColumnDef::new(DeliveryAccounts::Session).text().null())
                    .col(
                        ColumnDef::new(DeliveryAccounts::ExpiresAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(DeliveryAccounts::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(DeliveryOrders::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(DeliveryAccounts::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum DeliveryOrders {
    Table,
    Id,
    Provider,
    OrderRef,
    ChatId,
    MessageId,
    CardIsPhoto,
    MapKey,
    MapUpdatedAt,
    LocationMessageId,
    RequestedBy,
    Status,
    Snapshot,
    NextPollAt,
    CreatedAt,
    FinishedAt,
}

#[derive(DeriveIden)]
enum DeliveryAccounts {
    Table,
    Provider,
    AccessToken,
    RefreshToken,
    DeviceUuid,
    Session,
    ExpiresAt,
    UpdatedAt,
}
