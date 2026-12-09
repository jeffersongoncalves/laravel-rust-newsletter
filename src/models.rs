use laravel::db::{self, Json, col, values};
use laravel::model::model;
use laravel::time::Timestamp;

use crate::{NewsletterContentType, NewsletterStatus, RecipientDeliveryStatus, config};

const PIVOT: &str = "newsletter_email_group";

/// A newsletter. `content_type`, `status` are stored as the PHP enum values; read them with
/// [`current_content_type()`](Self::current_content_type) /
/// [`current_status()`](Self::current_status).
#[model(table = "newsletters")]
pub struct Newsletter {
    pub id: i64,
    pub subject: String,
    pub sender_name: Option<String>,
    pub sender_email: String,
    pub content: String,
    #[default]
    pub content_type: String,
    #[default]
    pub status: String,
    pub route: Option<String>,
    #[default]
    pub published: bool,
    #[default]
    pub send_unsubscribe_link: bool,
    #[default]
    pub send_webview_link: bool,
    pub scheduled_at: Option<Timestamp>,
    pub sent_at: Option<Timestamp>,
    #[default]
    pub total_recipients: i64,
    #[default]
    pub total_views: i64,
    pub utm_campaign: Option<String>,
    /// Storage paths on the `NEWSLETTER_ATTACHMENTS_DISK` disk (the PHP media collection).
    pub attachments: Option<Json<Vec<String>>>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Newsletter {
    /// The status column as a [`NewsletterStatus`] (draft when unknown).
    #[must_use]
    pub fn current_status(&self) -> NewsletterStatus {
        self.status.parse().unwrap_or(NewsletterStatus::Draft)
    }

    /// The content type column as a [`NewsletterContentType`] (rich text when unknown).
    #[must_use]
    pub fn current_content_type(&self) -> NewsletterContentType {
        self.content_type
            .parse()
            .unwrap_or(NewsletterContentType::RichText)
    }

    /// The PHP `is_fully_sent` attribute.
    #[must_use]
    pub fn is_fully_sent(&self) -> bool {
        self.current_status() == NewsletterStatus::Sent
    }

    /// The published newsletter whose `route` is `route` (the webview page).
    ///
    /// # Errors
    ///
    /// When the query fails.
    pub async fn find_published(route: &str) -> laravel::Result<Option<Self>> {
        Self::query()
            .filter(Self::route.eq(route.to_owned()) & Self::published.eq(true))
            .first()
            .await
    }

    /// Ids of the groups the newsletter goes to.
    ///
    /// # Errors
    ///
    /// When the query fails.
    pub async fn email_group_ids(&self) -> laravel::Result<Vec<i64>> {
        db::table(PIVOT)
            .filter(col("newsletter_id").eq(self.id))
            .pluck::<i64>("email_group_id")
            .await
    }

    /// The groups the newsletter goes to.
    ///
    /// # Errors
    ///
    /// When a query fails.
    pub async fn email_groups(&self) -> laravel::Result<Vec<EmailGroup>> {
        let ids = self.email_group_ids().await?;
        EmailGroup::query()
            .filter(EmailGroup::id.is_in(ids))
            .get()
            .await
    }

    /// Send the newsletter to `group` too (no-op when it already does).
    ///
    /// # Errors
    ///
    /// When a query fails.
    pub async fn attach_email_group(&self, group: &EmailGroup) -> laravel::Result<()> {
        if !self.email_group_ids().await?.contains(&group.id) {
            db::table(PIVOT)
                .insert(values! { newsletter_id: self.id, email_group_id: group.id })
                .await?;
        }
        Ok(())
    }

    /// Stop sending the newsletter to `group`.
    ///
    /// # Errors
    ///
    /// When the query fails.
    pub async fn detach_email_group(&self, group: &EmailGroup) -> laravel::Result<()> {
        db::table(PIVOT)
            .filter(col("newsletter_id").eq(self.id) & col("email_group_id").eq(group.id))
            .delete()
            .await?;
        Ok(())
    }

    /// The delivery log, oldest first.
    ///
    /// # Errors
    ///
    /// When the query fails.
    pub async fn sent_recipients(&self) -> laravel::Result<Vec<NewsletterSentRecipient>> {
        NewsletterSentRecipient::query()
            .filter(NewsletterSentRecipient::newsletter_id.eq(self.id))
            .order_by(NewsletterSentRecipient::id.asc())
            .get()
            .await
    }

    /// Public URLs of the attachments on the configured disk.
    ///
    /// # Errors
    ///
    /// When the disk doesn't exist or has no public URL.
    pub async fn attachment_urls(&self) -> laravel::Result<Vec<String>> {
        let Some(paths) = &self.attachments else {
            return Ok(Vec::new());
        };
        let disk = laravel::storage::disk(&config().attachments_disk)?;
        let mut urls = Vec::with_capacity(paths.0.len());
        for path in &paths.0 {
            urls.push(disk.url(path).await?);
        }
        Ok(urls)
    }
}

/// A mailing list.
#[model(table = "email_groups")]
pub struct EmailGroup {
    pub id: i64,
    pub title: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl EmailGroup {
    /// The group titled `title`, created when missing.
    ///
    /// # Errors
    ///
    /// When a query fails.
    pub async fn find_or_create_titled(title: &str) -> laravel::Result<Self> {
        if let Some(group) = Self::query()
            .filter(Self::title.eq(title.to_owned()))
            .first()
            .await?
        {
            return Ok(group);
        }
        laravel::model::create!(EmailGroup {
            title: title.to_owned()
        })
        .await
    }

    /// Every member, subscribed or not.
    ///
    /// # Errors
    ///
    /// When the query fails.
    pub async fn members(&self) -> laravel::Result<Vec<EmailGroupMember>> {
        EmailGroupMember::query()
            .filter(EmailGroupMember::email_group_id.eq(self.id))
            .order_by(EmailGroupMember::id.asc())
            .get()
            .await
    }

    /// Newsletters sent to this group.
    ///
    /// # Errors
    ///
    /// When a query fails.
    pub async fn newsletters(&self) -> laravel::Result<Vec<Newsletter>> {
        let ids = db::table(PIVOT)
            .filter(col("email_group_id").eq(self.id))
            .pluck::<i64>("newsletter_id")
            .await?;
        Newsletter::query()
            .filter(Newsletter::id.is_in(ids))
            .get()
            .await
    }

    /// Confirmed members who haven't unsubscribed (computed, never stored).
    ///
    /// # Errors
    ///
    /// When the query fails.
    pub async fn subscribers_count(&self) -> laravel::Result<u64> {
        EmailGroupMember::query()
            .filter(
                EmailGroupMember::email_group_id.eq(self.id)
                    & EmailGroupMember::unsubscribed.eq(false)
                    & EmailGroupMember::confirmed_at.is_not_null(),
            )
            .count()
            .await
    }
}

/// An address in a group: unconfirmed until the double opt-in link is followed.
#[model(table = "email_group_members")]
pub struct EmailGroupMember {
    pub id: i64,
    pub email_group_id: i64,
    pub email: String,
    #[default]
    pub unsubscribed: bool,
    pub unsubscribed_at: Option<Timestamp>,
    pub confirmed_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl EmailGroupMember {
    /// The member's group.
    ///
    /// # Errors
    ///
    /// When the query fails.
    pub async fn email_group(&self) -> laravel::Result<Option<EmailGroup>> {
        EmailGroup::find(self.email_group_id).await
    }
}

/// One delivery attempt of a newsletter to an address.
#[model(table = "newsletter_sent_recipients")]
pub struct NewsletterSentRecipient {
    pub id: i64,
    pub newsletter_id: i64,
    pub email: String,
    pub status: String,
    pub error_message: Option<String>,
    pub sent_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl NewsletterSentRecipient {
    /// The status column as a [`RecipientDeliveryStatus`] (failed when unknown).
    #[must_use]
    pub fn delivery_status(&self) -> RecipientDeliveryStatus {
        self.status
            .parse()
            .unwrap_or(RecipientDeliveryStatus::Failed)
    }

    /// The newsletter.
    ///
    /// # Errors
    ///
    /// When the query fails.
    pub async fn newsletter(&self) -> laravel::Result<Option<Newsletter>> {
        Newsletter::find(self.newsletter_id).await
    }
}
