//! Newsletters for Laravel for Rust.
//!
//! Newsletters go to email groups whose members subscribe through a double opt-in (signed
//! confirm link) and leave through a signed unsubscribe link. Sending queues one job per pending
//! recipient in a batch, logs every delivery in `newsletter_sent_recipients`, tags links with UTM
//! parameters, counts opens with a tracking pixel and marks the newsletter sent when the batch
//! finishes. Scheduled newsletters go out from the hourly `newsletter:send-scheduled` command.
//! Also: a public webview page, a subscribe form and a broken-link checker.

mod html;
mod lang;
mod models;

use std::fmt;
use std::str::FromStr;

use laravel::config::{Config, Env};
use laravel::console::{Console, clap};
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel::http::middleware::{Throttle, ValidateSignature};
use laravel::http::{Redirect, Request, Response, client};
use laravel::mail::{self, Mailable, Message};
use laravel::model::{create, update};
use laravel::queue::{Queueable, callback, job};
use laravel::time::{Timestamp, ToSpan};
use laravel::validation::Valid;
use laravel::view::{View, view};
use serde::Serialize;
use serde_json::json;

pub use html::{append_utm, append_utm_to_links, extract_urls};
pub use lang::{LOCALES, Messages, translate};
pub use models::{EmailGroup, EmailGroupMember, Newsletter, NewsletterSentRecipient};

/// Views namespace: `newsletter::subscribe`, `newsletter::mail.raw`...
pub const NAMESPACE: &str = "newsletter";

// ---- Config ----

/// Package config, read from the environment.
#[derive(Debug, Clone)]
pub struct NewsletterConfig {
    /// `NEWSLETTER_ROUTE_PREFIX`, default `newsletter`.
    pub route_prefix: String,
    /// `NEWSLETTER_DEFAULT_EMAIL_GROUP`, default `Website`: group of form subscriptions.
    pub default_email_group: String,
    /// `NEWSLETTER_SUBSCRIBE_FORM_ENABLED`, default true: `GET /{prefix}/subscribe`.
    pub subscribe_form_enabled: bool,
    /// `NEWSLETTER_SCHEDULE_ENABLED`, default true: run `newsletter:send-scheduled` hourly.
    pub schedule_enabled: bool,
    /// `NEWSLETTER_TRACKING_ENABLED`, default true: UTM tags and the open pixel.
    pub tracking_enabled: bool,
    /// `NEWSLETTER_LOCALE`, else `APP_LOCALE`, else `en`: texts of pages and mails.
    pub locale: String,
    /// `NEWSLETTER_ATTACHMENTS_DISK`, default `public`: disk of `Newsletter::attachments`.
    pub attachments_disk: String,
}

impl Default for NewsletterConfig {
    fn default() -> Self {
        Self {
            route_prefix: "newsletter".into(),
            default_email_group: "Website".into(),
            subscribe_form_enabled: true,
            schedule_enabled: true,
            tracking_enabled: true,
            locale: "en".into(),
            attachments_disk: "public".into(),
        }
    }
}

impl NewsletterConfig {
    fn from_env(env: &Env) -> Self {
        let d = Self::default();
        Self {
            route_prefix: env
                .get::<String>("NEWSLETTER_ROUTE_PREFIX")
                .map(|p| p.trim_matches('/').to_owned())
                .unwrap_or(d.route_prefix),
            default_email_group: env
                .get("NEWSLETTER_DEFAULT_EMAIL_GROUP")
                .unwrap_or(d.default_email_group),
            subscribe_form_enabled: env
                .get("NEWSLETTER_SUBSCRIBE_FORM_ENABLED")
                .unwrap_or(d.subscribe_form_enabled),
            schedule_enabled: env
                .get("NEWSLETTER_SCHEDULE_ENABLED")
                .unwrap_or(d.schedule_enabled),
            tracking_enabled: env
                .get("NEWSLETTER_TRACKING_ENABLED")
                .unwrap_or(d.tracking_enabled),
            locale: env
                .get::<String>("NEWSLETTER_LOCALE")
                .or_else(|| env.get("APP_LOCALE"))
                .filter(|l| !l.is_empty())
                .unwrap_or(d.locale),
            attachments_disk: env
                .get("NEWSLETTER_ATTACHMENTS_DISK")
                .unwrap_or(d.attachments_disk),
        }
    }

    /// The texts of [`locale`](Self::locale).
    #[must_use]
    pub fn messages(&self) -> &'static Messages {
        translate(&self.locale)
    }

    fn path(&self, path: &str) -> String {
        if self.route_prefix.is_empty() {
            format!("/{path}")
        } else {
            format!("/{}/{path}", self.route_prefix)
        }
    }
}

/// The registered config (defaults outside an app or without the provider).
#[must_use]
pub fn config() -> NewsletterConfig {
    laravel::config::config()
        .get::<NewsletterConfig>()
        .cloned()
        .unwrap_or_default()
}

// ---- Enums ----

macro_rules! string_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $value:literal, $label:ident),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const ALL: &[Self] = &[$(Self::$variant),+];

            /// The stored value (the PHP enum's backing value).
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $value),+ }
            }

            /// The translated label.
            #[must_use]
            pub const fn label(self, t: &Messages) -> &'static str {
                match self { $(Self::$variant => t.$label),+ }
            }
        }

        impl FromStr for $name {
            type Err = laravel::Error;

            fn from_str(value: &str) -> laravel::Result<Self> {
                match value {
                    $($value => Ok(Self::$variant),)+
                    other => Err(laravel::abort_with(
                        422,
                        format!("Unknown {} `{other}`.", stringify!($name)),
                    )),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

string_enum!(
    /// Draft → scheduled → sending → sent.
    NewsletterStatus {
        Draft => "draft", status_draft,
        Scheduled => "scheduled", status_scheduled,
        Sending => "sending", status_sending,
        Sent => "sent", status_sent,
    }
);

string_enum!(
    /// How `content` is written: HTML goes out as is, the others are rendered as Markdown.
    NewsletterContentType {
        RichText => "rich_text", content_rich_text,
        Markdown => "markdown", content_markdown,
        Html => "html", content_html,
    }
);

string_enum!(
    /// Outcome of one delivery.
    RecipientDeliveryStatus {
        Sent => "sent", recipient_sent,
        Failed => "failed", recipient_failed,
    }
);

// ---- Events (dispatched with laravel::event) ----

/// Dispatched by [`subscribe`].
#[derive(Debug, Clone)]
pub struct EmailGroupMemberSubscribed {
    pub member: EmailGroupMember,
}

/// Dispatched by [`confirm`].
#[derive(Debug, Clone)]
pub struct EmailGroupMemberConfirmed {
    pub member: EmailGroupMember,
}

/// Dispatched by [`unsubscribe`].
#[derive(Debug, Clone)]
pub struct EmailGroupMemberUnsubscribed {
    pub member: EmailGroupMember,
}

/// Dispatched by [`schedule`].
#[derive(Debug, Clone)]
pub struct NewsletterScheduled {
    pub newsletter: Newsletter,
}

/// Dispatched when the send batch finishes and the newsletter is marked sent.
#[derive(Debug, Clone)]
pub struct NewsletterSent {
    pub newsletter: Newsletter,
}

// ---- Subscriptions ----

fn invalid(message: &str) -> laravel::Error {
    laravel::abort_with(422, message.to_owned())
}

/// Add `email` to the group titled `group` (the default group when `None`), both created when
/// missing, queue the [`ConfirmSubscriptionMail`] and dispatch [`EmailGroupMemberSubscribed`].
/// An existing member is returned as is (and gets the confirmation mail again).
///
/// # Errors
///
/// When a query, the mail queue or a listener fails.
pub async fn subscribe(email: &str, group: Option<&str>) -> laravel::Result<EmailGroupMember> {
    let title = group.map_or_else(|| config().default_email_group, str::to_owned);
    let group = EmailGroup::find_or_create_titled(&title).await?;
    let existing = EmailGroupMember::query()
        .filter(
            EmailGroupMember::email_group_id.eq(group.id)
                & EmailGroupMember::email.eq(email.to_owned()),
        )
        .first()
        .await?;
    let member = match existing {
        Some(member) => member,
        None => {
            create!(EmailGroupMember {
                email_group_id: group.id,
                email: email.to_owned(),
                unsubscribed_at: None::<Timestamp>,
                confirmed_at: None::<Timestamp>,
            })
            .await?
        }
    };
    mail::to(member.email.clone())
        .queue(ConfirmSubscriptionMail {
            member: member.clone(),
        })
        .await?;
    laravel::event::dispatch(EmailGroupMemberSubscribed {
        member: member.clone(),
    })
    .await?;
    Ok(member)
}

/// Set `confirmed_at` and dispatch [`EmailGroupMemberConfirmed`].
///
/// # Errors
///
/// When the write or a listener fails.
pub async fn confirm(member: &mut EmailGroupMember) -> laravel::Result<()> {
    update!(member {
        confirmed_at: Some(laravel::now().timestamp())
    })
    .await?;
    laravel::event::dispatch(EmailGroupMemberConfirmed {
        member: member.clone(),
    })
    .await
}

/// Flag the member unsubscribed (with the time) and dispatch [`EmailGroupMemberUnsubscribed`].
///
/// # Errors
///
/// When the write or a listener fails.
pub async fn unsubscribe(member: &mut EmailGroupMember) -> laravel::Result<()> {
    update!(member {
        unsubscribed: true,
        unsubscribed_at: Some(laravel::now().timestamp()),
    })
    .await?;
    laravel::event::dispatch(EmailGroupMemberUnsubscribed {
        member: member.clone(),
    })
    .await
}

// ---- Sending ----

/// Mark the newsletter scheduled for `at` and dispatch [`NewsletterScheduled`].
///
/// # Errors
///
/// When the write or a listener fails.
pub async fn schedule(newsletter: &mut Newsletter, at: Timestamp) -> laravel::Result<()> {
    update!(newsletter {
        status: NewsletterStatus::Scheduled.as_str().to_owned(),
        scheduled_at: Some(at),
    })
    .await?;
    laravel::event::dispatch(NewsletterScheduled {
        newsletter: newsletter.clone(),
    })
    .await
}

/// Distinct emails of the confirmed, still subscribed members of the newsletter's groups that
/// haven't received it yet (a failed delivery is retried).
///
/// # Errors
///
/// When a query fails.
pub async fn resolve_recipients(newsletter: &Newsletter) -> laravel::Result<Vec<String>> {
    let groups = newsletter.email_group_ids().await?;
    let already_sent: Vec<String> = NewsletterSentRecipient::query()
        .filter(
            NewsletterSentRecipient::newsletter_id.eq(newsletter.id)
                & NewsletterSentRecipient::status.eq(RecipientDeliveryStatus::Sent.as_str()),
        )
        .pluck(NewsletterSentRecipient::email)
        .await?;
    let emails: Vec<String> = EmailGroupMember::query()
        .filter(
            EmailGroupMember::email_group_id.is_in(groups)
                & EmailGroupMember::unsubscribed.eq(false)
                & EmailGroupMember::confirmed_at.is_not_null(),
        )
        .order_by(EmailGroupMember::id.asc())
        .pluck(EmailGroupMember::email)
        .await?;
    let mut recipients: Vec<String> = Vec::new();
    for email in emails {
        if !already_sent.contains(&email) && !recipients.contains(&email) {
            recipients.push(email);
        }
    }
    Ok(recipients)
}

/// `FILTER_VALIDATE_EMAIL`-ish: one `@`, a non-empty local part, a dotted domain, no spaces.
fn is_valid_email(email: &str) -> bool {
    // ponytail: shape check only; the mail transport rejects what slips through.
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !email.chars().any(char::is_whitespace)
}

/// Queue one [`SendNewsletterEmailJob`] per pending recipient as a batch, mark the newsletter
/// `sending`, and mark it `sent` (dispatching [`NewsletterSent`]) when the batch finishes.
///
/// # Errors
///
/// `422` when it was already sent, the sender email is invalid or nobody is pending; otherwise
/// when a query or the dispatch fails.
pub async fn send(newsletter: &mut Newsletter) -> laravel::Result<()> {
    if newsletter.current_status() == NewsletterStatus::Sent {
        return Err(invalid("This newsletter has already been sent."));
    }
    if !is_valid_email(&newsletter.sender_email) {
        return Err(invalid(
            "The newsletter sender_email is not a valid email address.",
        ));
    }
    let recipients = resolve_recipients(newsletter).await?;
    if recipients.is_empty() {
        return Err(invalid(
            "The newsletter has no pending recipients to send to.",
        ));
    }
    update!(newsletter {
        status: NewsletterStatus::Sending.as_str().to_owned()
    })
    .await?;
    let id = newsletter.id;
    let jobs: Vec<SendNewsletterEmailJob> = recipients
        .into_iter()
        .map(|email| SendNewsletterEmailJob {
            newsletter_id: id,
            email,
        })
        .collect();
    laravel::queue::batch(jobs)
        .name(format!("newsletter:{id}"))
        .allow_failures()
        .finally(MarkNewsletterSent { newsletter_id: id })
        .await?;
    if let Some(fresh) = Newsletter::find(id).await? {
        *newsletter = fresh;
    }
    Ok(())
}

/// Send the newsletter to `email` right away (no unsubscribe link, nothing logged).
///
/// # Errors
///
/// When the mail can't be built or sent.
pub async fn send_test(newsletter: &Newsletter, email: &str) -> laravel::Result<()> {
    mail::to(email.to_owned())
        .send(NewsletterMail {
            newsletter: newsletter.clone(),
            member_id: None,
        })
        .await?;
    Ok(())
}

/// Delivers a newsletter to one address and logs the outcome. A mail failure is logged as
/// `failed`, not retried.
#[derive(Queueable)]
pub struct SendNewsletterEmailJob {
    pub newsletter_id: i64,
    pub email: String,
}

#[job(name = "newsletter.send-email")]
impl SendNewsletterEmailJob {
    async fn handle(self) -> laravel::Result<()> {
        let Some(newsletter) = Newsletter::find(self.newsletter_id).await? else {
            return Ok(());
        };
        let groups = newsletter.email_group_ids().await?;
        let member = EmailGroupMember::query()
            .filter(
                EmailGroupMember::email_group_id.is_in(groups)
                    & EmailGroupMember::email.eq(self.email.clone()),
            )
            .first()
            .await?;
        let mail = NewsletterMail {
            newsletter,
            member_id: member.map(|m| m.id),
        };
        let (status, error_message, sent_at) = match mail::to(self.email.clone()).send(mail).await {
            Ok(_) => (
                RecipientDeliveryStatus::Sent,
                None,
                Some(laravel::now().timestamp()),
            ),
            Err(error) => (
                RecipientDeliveryStatus::Failed,
                Some(error.to_string()),
                None,
            ),
        };
        create!(NewsletterSentRecipient {
            newsletter_id: self.newsletter_id,
            email: self.email,
            status: status.as_str().to_owned(),
            error_message,
            sent_at,
        })
        .await?;
        Newsletter::query()
            .filter(Newsletter::id.eq(self.newsletter_id))
            .increment(Newsletter::total_recipients, 1)
            .await?;
        Ok(())
    }
}

/// The batch's `finally`: status `sent`, `sent_at` now, [`NewsletterSent`].
#[derive(Queueable)]
pub struct MarkNewsletterSent {
    pub newsletter_id: i64,
}

#[callback(name = "newsletter.mark-sent")]
impl MarkNewsletterSent {
    async fn finally(self) -> laravel::Result<()> {
        let Some(mut newsletter) = Newsletter::find(self.newsletter_id).await? else {
            return Ok(());
        };
        update!(newsletter {
            status: NewsletterStatus::Sent.as_str().to_owned(),
            sent_at: Some(laravel::now().timestamp()),
        })
        .await?;
        laravel::event::dispatch(NewsletterSent { newsletter }).await
    }
}

/// [`send`] every scheduled newsletter whose `scheduled_at` has passed; returns how many.
///
/// # Errors
///
/// When the query fails. A newsletter that can't be sent (no recipients...) is skipped and
/// reported.
pub async fn send_scheduled() -> laravel::Result<usize> {
    let due = Newsletter::query()
        .filter(
            Newsletter::status.eq(NewsletterStatus::Scheduled.as_str())
                & Newsletter::scheduled_at.le(laravel::now().timestamp()),
        )
        .order_by(Newsletter::id.asc())
        .get()
        .await?;
    let mut sent = 0;
    for mut newsletter in due {
        match send(&mut newsletter).await {
            Ok(()) => sent += 1,
            Err(error) => laravel::report(error),
        }
    }
    Ok(sent)
}

/// Queued by `newsletter:send-scheduled`: runs [`send_scheduled`].
#[derive(Queueable)]
pub struct SendScheduledNewslettersJob {}

#[job(name = "newsletter.send-scheduled")]
impl SendScheduledNewslettersJob {
    async fn handle(self) -> laravel::Result<()> {
        send_scheduled().await.map(drop)
    }
}

/// `newsletter:send-scheduled`: queue [`SendScheduledNewslettersJob`].
#[derive(clap::Parser)]
#[command(
    name = "newsletter:send-scheduled",
    about = "Dispatch the job that sends scheduled newsletters that are due"
)]
pub struct SendScheduledNewslettersCommand;

#[laravel::console::command]
impl SendScheduledNewslettersCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        SendScheduledNewslettersJob {}.dispatch().await?;
        console.line("Scheduled newsletters dispatch job queued.");
        Ok(())
    }
}

// ---- Links ----

/// A link of the content that didn't answer with a status below 400.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrokenLink {
    pub url: String,
    /// `None` when the host couldn't be reached.
    pub status: Option<u16>,
    pub error: Option<String>,
}

/// Check every `<a href>` and `<img src>` URL of the content (`HEAD`, then `GET` on `405`) and
/// return the broken ones.
pub async fn find_broken_links(newsletter: &Newsletter) -> Vec<BrokenLink> {
    let mut broken = Vec::new();
    for url in extract_urls(&newsletter.content) {
        let mut response = client::head(url.clone()).send().await;
        if matches!(&response, Ok(r) if r.status().as_u16() == 405) {
            response = client::get(url.clone()).send().await;
        }
        match response {
            Ok(r) if r.status().as_u16() < 400 => {}
            Ok(r) => broken.push(BrokenLink {
                url,
                status: Some(r.status().as_u16()),
                error: None,
            }),
            Err(error) => broken.push(BrokenLink {
                url,
                status: None,
                error: Some(error.to_string()),
            }),
        }
    }
    broken
}

/// The open-tracking pixel URL of a newsletter.
#[must_use]
pub fn tracking_pixel_url(newsletter: &Newsletter) -> String {
    laravel::url::to(&config().path(&format!("track/{}/open.gif", newsletter.id)))
}

/// UTM-tag the `http(s)` links of `html` and, when `send_webview_link` is on (as in PHP), append
/// the tracking pixel. Untouched when blank or with tracking disabled.
#[must_use]
pub fn inject_tracking(html: &str, newsletter: &Newsletter) -> String {
    if html.trim().is_empty() || !config().tracking_enabled {
        return html.to_owned();
    }
    let mut html = append_utm_to_links(html, newsletter.utm_campaign.as_deref());
    if newsletter.send_webview_link {
        html.push_str(&format!(
            r#"<img src="{}" width="1" height="1" alt="" style="display:none;border:0;">"#,
            tracking_pixel_url(newsletter)
        ));
    }
    html
}

// ---- Mail ----

fn markdown(text: &str) -> String {
    let mut out = String::new();
    pulldown_cmark::html::push_html(&mut out, pulldown_cmark::Parser::new(text));
    out
}

/// A newsletter to one address: tracked content, the sender as `from` and, for a member when
/// `send_unsubscribe_link` is on, a 30-day signed unsubscribe link.
#[derive(Debug, Clone)]
pub struct NewsletterMail {
    pub newsletter: Newsletter,
    /// The recipient's membership, for the unsubscribe link.
    pub member_id: Option<i64>,
}

impl NewsletterMail {
    /// The signed unsubscribe URL, `None` without a member or with the link turned off.
    ///
    /// # Errors
    ///
    /// Without `APP_KEY`.
    pub fn unsubscribe_url(&self) -> laravel::Result<Option<String>> {
        match self.member_id {
            Some(id) if self.newsletter.send_unsubscribe_link => {
                laravel::url::temporary_signed_route(unsubscribe_page, 30.days(), id).map(Some)
            }
            _ => Ok(None),
        }
    }
}

impl Mailable for NewsletterMail {
    fn build(&self) -> laravel::Result<Message> {
        let newsletter = &self.newsletter;
        // Markdown is rendered before tracking, so its links get the UTM tags too.
        let (name, content) = match newsletter.current_content_type() {
            NewsletterContentType::Html => ("mail.raw", newsletter.content.clone()),
            _ => ("mail.markdown", markdown(&newsletter.content)),
        };
        let content = inject_tracking(&content, newsletter);
        let body = view(
            format!("{NAMESPACE}::{name}"),
            json!({
                "subject": newsletter.subject,
                "content": content,
                "unsubscribe_url": self.unsubscribe_url()?,
                "t": config().messages(),
            }),
        )
        .render()?;
        let mut message = Message::new()
            .subject(newsletter.subject.clone())
            .html(body.into_string());
        if !newsletter.sender_email.is_empty() {
            message = message.from((
                newsletter.sender_email.clone(),
                newsletter.sender_name.clone().unwrap_or_default(),
            ));
        }
        Ok(message)
    }
}

/// The double opt-in mail with a 7-day signed confirm link.
#[derive(Debug, Clone)]
pub struct ConfirmSubscriptionMail {
    pub member: EmailGroupMember,
}

impl ConfirmSubscriptionMail {
    /// The signed confirm URL.
    ///
    /// # Errors
    ///
    /// Without `APP_KEY`.
    pub fn confirm_url(&self) -> laravel::Result<String> {
        laravel::url::temporary_signed_route(confirm_page, 7.days(), self.member.id)
    }
}

impl Mailable for ConfirmSubscriptionMail {
    fn build(&self) -> laravel::Result<Message> {
        let t = config().messages();
        let body = view(
            format!("{NAMESPACE}::mail.confirm-subscription"),
            json!({ "confirm_url": self.confirm_url()?, "t": t }),
        )
        .render()?;
        Ok(Message::new()
            .subject(t.confirm_subject)
            .html(body.into_string()))
    }
}

// ---- Routes ----

/// Form input of `POST /{prefix}/subscribe`.
#[laravel::input]
#[validate(anyone)]
pub struct SubscribeInput {
    #[validate(required, email)]
    pub email: String,
    pub group: Option<String>,
}

fn page(name: &str, extra: serde_json::Value) -> View {
    let config = config();
    let mut data = json!({
        "t": config.messages(),
        "lang": config.locale.replace('_', "-"),
        "subscribe_url": laravel::url::to(&config.path("subscribe")),
    });
    if let (Some(data), serde_json::Value::Object(extra)) = (data.as_object_mut(), extra) {
        data.extend(extra);
    }
    view(format!("{NAMESPACE}::{name}"), data)
}

async fn member(request: &Request) -> laravel::Result<EmailGroupMember> {
    let id: i64 = request
        .route("member")
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| laravel::abort(404))?;
    EmailGroupMember::find(id)
        .await?
        .ok_or_else(|| laravel::abort(404))
}

/// `GET /{prefix}/subscribe`: the subscribe form.
pub async fn subscribe_form() -> View {
    page("subscribe", json!({}))
}

/// `POST /{prefix}/subscribe` (6 a minute): validate `email` (and optional `group`), subscribe,
/// redirect back with the `status` flash. Invalid input redirects back with errors.
///
/// # Errors
///
/// When [`subscribe`] fails.
pub async fn subscribe_submit(Valid(input): Valid<SubscribeInput>) -> laravel::Result<Redirect> {
    subscribe(
        &input.email,
        input.group.as_deref().filter(|g| !g.is_empty()),
    )
    .await?;
    Ok(Redirect::back().with("status", config().messages().subscribed))
}

/// Signed `GET /{prefix}/confirm/{member}`: confirm the subscription.
///
/// # Errors
///
/// `404` for an unknown member, or when the write fails.
pub async fn confirm_page(request: Request) -> laravel::Result<View> {
    let mut member = member(&request).await?;
    confirm(&mut member).await?;
    Ok(page("confirmed", json!({ "email": member.email })))
}

/// Signed `GET /{prefix}/unsubscribe/{member}`: unsubscribe.
///
/// # Errors
///
/// `404` for an unknown member, or when the write fails.
pub async fn unsubscribe_page(request: Request) -> laravel::Result<View> {
    let mut member = member(&request).await?;
    unsubscribe(&mut member).await?;
    Ok(page("unsubscribed", json!({ "email": member.email })))
}

/// A 1x1 transparent GIF.
pub const PIXEL: &[u8] = &[
    0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xff, 0xff, 0xff, 0x21, 0xf9, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00, 0x2c, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x01, 0x4c, 0x00, 0x3b,
];

/// `GET /{prefix}/track/{newsletter}/open.gif`: count an open, answer the pixel.
///
/// # Errors
///
/// `404` for an unknown newsletter, or when the update fails.
pub async fn track_open(request: Request) -> laravel::Result<Response> {
    let id: i64 = request
        .route("newsletter")
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| laravel::abort(404))?;
    let updated = Newsletter::query()
        .filter(Newsletter::id.eq(id))
        .increment(Newsletter::total_views, 1)
        .await?;
    if updated == 0 {
        return Err(laravel::abort(404));
    }
    Ok(Response::new(PIXEL.to_vec()).with_headers([
        ("content-type", "image/gif"),
        (
            "cache-control",
            "no-store, no-cache, must-revalidate, max-age=0",
        ),
    ]))
}

/// `GET /{prefix}/{route}`: the published newsletter whose `route` matches.
///
/// # Errors
///
/// `404` when none is published under that route.
pub async fn webview(request: Request) -> laravel::Result<View> {
    let route = request.route("route").unwrap_or_default().to_owned();
    let newsletter = Newsletter::find_published(&route)
        .await?
        .ok_or_else(|| laravel::abort(404))?;
    Ok(page(
        "webview",
        json!({ "subject": newsletter.subject, "content": newsletter.content }),
    ))
}

// ---- Provider ----

/// Registers the config, migration, views, the `web` routes under the prefix, the
/// `newsletter:send-scheduled` command and (unless disabled) its hourly schedule.
#[derive(Debug, Clone, Copy, Default)]
pub struct NewsletterServiceProvider;

impl ServiceProvider for NewsletterServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(NewsletterConfig::from_env(env));
    }

    fn register(&self, app: &mut Registrar) {
        let config = app
            .config()
            .get::<NewsletterConfig>()
            .cloned()
            .unwrap_or_default();
        app.migrations().add(migrations());
        app.views()
            .namespace(NAMESPACE, laravel::embed!("resources/views"));
        app.commands().add::<SendScheduledNewslettersCommand>();
        if config.schedule_enabled {
            app.schedule().command("newsletter:send-scheduled").hourly();
        }
        app.routing().web(move |route| {
            if config.subscribe_form_enabled {
                route.get(&config.path("subscribe"), subscribe_form);
            }
            route
                .post(&config.path("subscribe"), subscribe_submit)
                .middleware(Throttle::per_minute(6).bucket("newsletter-subscribe"));
            route
                .get(&config.path("confirm/{member}"), confirm_page)
                .middleware(ValidateSignature);
            route
                .get(&config.path("unsubscribe/{member}"), unsubscribe_page)
                .middleware(ValidateSignature);
            route.get(&config.path("track/{newsletter}/open.gif"), track_open);
            route.get(&config.path("{route}"), webview);
        });
    }
}

laravel::db::migrations!(fn migrations = "database/migrations");

#[cfg(test)]
mod tests {
    use super::is_valid_email;

    #[test]
    fn email_shape() {
        assert!(is_valid_email("news@example.com"));
        for bad in [
            "",
            "news",
            "news@",
            "@example.com",
            "a b@example.com",
            "a@b",
            "a@@b.com",
        ] {
            assert!(!is_valid_email(bad), "{bad}");
        }
    }
}
