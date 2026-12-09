use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("newsletters", |table| {
            table.id();
            table.string("subject");
            table.string("sender_name").nullable();
            table.string("sender_email");
            table.long_text("content");
            table.string("content_type").default("rich_text");
            table.string("status").default("draft").index();
            table.string("route").nullable().unique();
            table.boolean("published").default(false);
            table.boolean("send_unsubscribe_link").default(true);
            table.boolean("send_webview_link").default(false);
            table.timestamp("scheduled_at").nullable();
            table.timestamp("sent_at").nullable();
            table.integer("total_recipients").default(0);
            table.integer("total_views").default(0);
            table.string("utm_campaign").nullable();
            // Replaces spatie/laravel-medialibrary's `attachments` collection: storage paths.
            table.json("attachments").nullable();
            table.timestamp("created_at");
            table.timestamp("updated_at");
        })
        .await?;
    tx.schema()
        .create("email_groups", |table| {
            table.id();
            table.string("title").unique();
            table.timestamp("created_at");
            table.timestamp("updated_at");
        })
        .await?;
    tx.schema()
        .create("email_group_members", |table| {
            table.id();
            table
                .foreign_id("email_group_id")
                .references("email_groups")
                .cascade_on_delete();
            table.string("email");
            table.boolean("unsubscribed").default(false);
            table.timestamp("unsubscribed_at").nullable();
            table.timestamp("confirmed_at").nullable();
            table.timestamp("created_at");
            table.timestamp("updated_at");
            table.unique(["email_group_id", "email"]);
        })
        .await?;
    tx.schema()
        .create("newsletter_email_group", |table| {
            table
                .foreign_id("newsletter_id")
                .references("newsletters")
                .cascade_on_delete();
            table
                .foreign_id("email_group_id")
                .references("email_groups")
                .cascade_on_delete();
            table.primary(["newsletter_id", "email_group_id"]);
        })
        .await?;
    tx.schema()
        .create("newsletter_sent_recipients", |table| {
            table.id();
            table
                .foreign_id("newsletter_id")
                .references("newsletters")
                .cascade_on_delete();
            table.string("email");
            table.string("status");
            table.text("error_message").nullable();
            table.timestamp("sent_at").nullable();
            table.timestamp("created_at");
            table.timestamp("updated_at");
            table.index(["newsletter_id", "email"]);
            table.index(["newsletter_id", "status"]);
        })
        .await
}
