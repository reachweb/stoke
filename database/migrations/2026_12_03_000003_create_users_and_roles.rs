use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("users", |table| {
            table.id();
            table.string("name");
            table.string("email").unique();
            table.timestamp("email_verified_at").nullable();
            table.string("password");
            table.remember_token();
            table.boolean("is_super_admin").default(false);
            table.timestamps();
        })
        .await?;

    tx.schema()
        .create("roles", |table| {
            table.id();
            table.string("handle").unique();
            table.string("title");
            table.json("permissions").default("[]");
            table.timestamps();
        })
        .await?;

    tx.schema()
        .create("user_roles", |table| {
            table.foreign_id("user_id").constrained().cascade_on_delete();
            table.foreign_id("role_id").constrained().cascade_on_delete();

            table.primary(["user_id", "role_id"]);
            table.index("role_id");
        })
        .await?;

    Ok(())
}
