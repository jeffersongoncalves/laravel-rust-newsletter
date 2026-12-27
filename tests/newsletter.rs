use laravel::config::Env;
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel::http::client;
use laravel::mail;
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use laravel_rust_newsletter::{
    ConfirmSubscriptionMail, EmailGroup, EmailGroupMember, EmailGroupMemberConfirmed,
    EmailGroupMemberSubscribed, EmailGroupMemberUnsubscribed, Newsletter, NewsletterContentType,
    NewsletterMail, NewsletterScheduled, NewsletterSent, NewsletterSentRecipient,
    NewsletterServiceProvider, NewsletterStatus, RecipientDeliveryStatus, find_broken_links,
    inject_tracking, resolve_recipients, schedule, send, send_scheduled, send_test, subscribe,
    translate,
};

laravel::db::migrations!(fn queue_migrations = "tests/migrations");

/// The queue's `jobs`/`job_batches` tables, which the app owns.
struct QueueTables;

impl ServiceProvider for QueueTables {
    fn register(&self, app: &mut Registrar) {
        app.migrations().add(queue_migrations());
    }
}

fn app(name: &str, extra: &[(&'static str, &'static str)]) -> Application {
    let mut env = vec![
        ("APP_ENV".to_owned(), "testing".to_owned()),
        (
            "APP_KEY".to_owned(),
            "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned(),
        ),
        ("APP_URL".to_owned(), "https://example.com".to_owned()),
        ("SESSION_DRIVER".to_owned(), "memory".to_owned()),
        ("QUEUE_CONNECTION".to_owned(), "sync".to_owned()),
        ("DB_CONNECTION".to_owned(), "primary".to_owned()),
        (
            "DATABASE_URL".to_owned(),
            format!("sqlite://target/newsletter-{name}.sqlite?mode=rwc"),
        ),
    ];
    env.extend(
        extra
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    Application::configure()
        .replace_env(Env::from_iter(env))
        .with_providers(|providers| {
            providers.add(QueueTables);
            providers.add(NewsletterServiceProvider);
        })
        .refresh_database()
        .create()
}

async fn newsletter(subject: &str) -> laravel::Result<Newsletter> {
    create!(Newsletter {
        subject: subject.to_owned(),
        sender_name: Some("Acme".to_owned()),
        sender_email: "news@example.com".to_owned(),
        content: r#"<p>Hello <a href="https://acme.test/post?id=1">read</a></p>"#.to_owned(),
        content_type: "html".to_owned(),
        route: Some(subject.to_lowercase().replace(' ', "-")),
        utm_campaign: Some("weekly".to_owned()),
        scheduled_at: None::<Timestamp>,
        sent_at: None::<Timestamp>,
        attachments: None,
    })
    .await
}

async fn group(title: &str) -> laravel::Result<EmailGroup> {
    create!(EmailGroup {
        title: title.to_owned()
    })
    .await
}

async fn member(
    group: &EmailGroup,
    email: &str,
    confirmed: bool,
    unsubscribed: bool,
) -> laravel::Result<EmailGroupMember> {
    create!(EmailGroupMember {
        email_group_id: group.id,
        email: email.to_owned(),
        unsubscribed,
        unsubscribed_at: unsubscribed.then(Timestamp::now),
        confirmed_at: confirmed.then(Timestamp::now),
    })
    .await
}

#[tokio::test]
async fn sends_to_every_confirmed_subscriber_and_marks_it_sent() {
    app("send", &[])
        .scope(async || {
            let emails = mail::fake();
            let events = laravel::event::fake();
            let mut n = newsletter("Weekly").await?;
            let g = group("Weekly Digest").await?;
            n.attach_email_group(&g).await?;
            n.attach_email_group(&g).await?;
            for email in ["a@example.com", "b@example.com", "c@example.com"] {
                member(&g, email, true, false).await?;
            }

            send(&mut n).await?;

            assert_eq!(n.current_status(), NewsletterStatus::Sent);
            assert!(n.sent_at.is_some() && n.is_fully_sent());
            assert_eq!(n.total_recipients, 3);
            let log = n.sent_recipients().await?;
            assert_eq!(log.len(), 3);
            for r in &log {
                assert_eq!(
                    r.delivery_status(),
                    RecipientDeliveryStatus::Sent,
                    "{:?}",
                    r.error_message
                );
                assert!(r.sent_at.is_some());
            }
            for email in ["a@example.com", "b@example.com", "c@example.com"] {
                emails.assert_sent_where::<NewsletterMail>(|sent| {
                    sent.has_to(email)
                        && sent.subject() == "Weekly"
                        && sent.html().is_some_and(|h| {
                            h.contains("utm_source=newsletter&amp;utm_medium=email&amp;utm_campaign=weekly")
                                && h.contains("/newsletter/unsubscribe/")
                                && h.contains("signature=")
                        })
                });
            }
            events.assert_dispatched_times::<NewsletterSent>(1);
            assert!(resolve_recipients(&n).await?.is_empty());

            // Sent once: never again.
            let error = send(&mut n).await.unwrap_err();
            assert!(error.to_string().contains("already been sent"), "{error}");
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn ignores_unsubscribed_and_unconfirmed_members() {
    app("filters", &[])
        .scope(async || {
            let _emails = mail::fake();
            let mut n = newsletter("Filters").await?;
            let g = group("List").await?;
            let other = group("Other").await?;
            n.attach_email_group(&g).await?;
            n.attach_email_group(&other).await?;
            member(&g, "ok@example.com", true, false).await?;
            member(&other, "ok@example.com", true, false).await?;
            member(&g, "pending@example.com", false, false).await?;
            member(&g, "gone@example.com", true, true).await?;

            assert_eq!(resolve_recipients(&n).await?, ["ok@example.com"]);
            send(&mut n).await?;
            assert_eq!(n.sent_recipients().await?.len(), 1);
            assert_eq!(g.subscribers_count().await?, 1);
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn refuses_to_send_without_recipients_or_a_valid_sender() {
    app("refuse", &[])
        .scope(async || {
            let mut n = newsletter("Empty").await?;
            let error = send(&mut n).await.unwrap_err();
            assert!(
                error.to_string().contains("no pending recipients"),
                "{error}"
            );
            assert_eq!(n.current_status(), NewsletterStatus::Draft);

            update!(n {
                sender_email: "not-an-email".to_owned()
            })
            .await?;
            let error = send(&mut n).await.unwrap_err();
            assert!(error.to_string().contains("sender_email"), "{error}");
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn sends_only_scheduled_newsletters_that_are_due() {
    let app = app("scheduled", &[]);
    app.scope(async || {
        let _emails = mail::fake();
        let events = laravel::event::fake();
        let g = group("Everyone").await?;
        member(&g, "a@example.com", true, false).await?;
        let mut due = newsletter("Due").await?;
        due.attach_email_group(&g).await?;
        schedule(&mut due, laravel::now().timestamp() - 1.minute()).await?;
        let mut later = newsletter("Later").await?;
        later.attach_email_group(&g).await?;
        schedule(&mut later, laravel::now().timestamp() + 24.hours()).await?;
        events.assert_dispatched_times::<NewsletterScheduled>(2);
        assert_eq!(later.current_status(), NewsletterStatus::Scheduled);

        assert_eq!(send_scheduled().await?, 1);
        let due = Newsletter::find(due.id).await?.unwrap();
        let later = Newsletter::find(later.id).await?.unwrap();
        assert_eq!(due.current_status(), NewsletterStatus::Sent);
        assert_eq!(later.current_status(), NewsletterStatus::Scheduled);
        Ok::<(), laravel::Error>(())
    })
    .await
    .unwrap();
    app.command("newsletter:send-scheduled")
        .await
        .assert_successful()
        .assert_output_contains("Scheduled newsletters dispatch job queued.");
}

#[tokio::test]
async fn subscribes_confirms_and_unsubscribes_through_signed_routes() {
    let app = app("lifecycle", &[]);
    let (member, confirm_url) = app
        .scope(async || {
            let emails = mail::fake();
            let events = laravel::event::fake();
            let member = subscribe("subscriber@example.com", Some("Weekly Digest")).await?;
            assert!(member.confirmed_at.is_none());
            let again = subscribe("subscriber@example.com", Some("Weekly Digest")).await?;
            assert_eq!(again.id, member.id);
            assert_eq!(EmailGroup::query().count().await?, 1);
            emails.assert_queued_where::<ConfirmSubscriptionMail>(|queued| {
                queued.has_to("subscriber@example.com")
                    && queued.subject() == "Confirm your subscription"
                    && queued
                        .html()
                        .is_some_and(|h| h.contains("/newsletter/confirm/"))
            });
            events.assert_dispatched_times::<EmailGroupMemberSubscribed>(2);
            let url = ConfirmSubscriptionMail {
                member: member.clone(),
            }
            .confirm_url()?;
            Ok::<_, laravel::Error>((member, url))
        })
        .await
        .unwrap();

    app.get(format!("{confirm_url}&tampered=1"))
        .await
        .assert_status(403);
    app.get(&confirm_url)
        .await
        .assert_ok()
        .assert_see("Subscription Confirmed");

    let unsubscribe_url = app
        .scope(async || {
            let fresh = EmailGroupMember::find(member.id).await?.unwrap();
            assert!(fresh.confirmed_at.is_some());
            let n = newsletter("Links").await?;
            let mail = NewsletterMail {
                newsletter: n,
                member_id: Some(member.id),
            };
            Ok::<_, laravel::Error>(mail.unsubscribe_url()?.unwrap())
        })
        .await
        .unwrap();
    app.get(&unsubscribe_url)
        .await
        .assert_ok()
        .assert_see("Unsubscribed");
    app.scope(async || {
        let fresh = EmailGroupMember::find(member.id).await?.unwrap();
        assert!(fresh.unsubscribed && fresh.unsubscribed_at.is_some());
        Ok::<(), laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rejects_an_expired_confirmation_link_and_fires_events() {
    let app = app("expired", &[]);
    let (id, expired) = app
        .scope(async || {
            let g = group("List").await?;
            let m = member(&g, "late@example.com", false, false).await?;
            let url = ConfirmSubscriptionMail { member: m.clone() }.confirm_url()?;
            Ok::<_, laravel::Error>((m.id, url))
        })
        .await
        .unwrap();
    // The confirm link lasts 7 days.
    app.travel(8.days());
    app.get(&expired).await.assert_status(403);
    app.travel_back();
    app.get(format!("/newsletter/confirm/{id}"))
        .await
        .assert_status(403);
    app.scope(async || {
        let events = laravel::event::fake();
        let mut m = EmailGroupMember::find(id).await?.unwrap();
        assert!(m.confirmed_at.is_none());
        laravel_rust_newsletter::confirm(&mut m).await?;
        laravel_rust_newsletter::unsubscribe(&mut m).await?;
        events.assert_dispatched_times::<EmailGroupMemberConfirmed>(1);
        events.assert_dispatched_times::<EmailGroupMemberUnsubscribed>(1);
        Ok::<(), laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn subscribe_form_validates_and_subscribes() {
    let app = app("form", &[("APP_LOCALE", "pt_BR")]);
    app.get("/newsletter/subscribe")
        .await
        .assert_ok()
        .assert_see("Inscreva-se em nossa newsletter")
        .assert_see("_token");
    app.post("/newsletter/subscribe")
        .header("sec-fetch-site", "same-origin")
        .header("referer", "https://example.com/newsletter/subscribe")
        .form([("email", "not-an-email")])
        .await
        .assert_redirect_to("https://example.com/newsletter/subscribe")
        .assert_invalid(&["email"]);
    app.post("/newsletter/subscribe")
        .header("sec-fetch-site", "same-origin")
        .header("referer", "https://example.com/newsletter/subscribe")
        .form([("email", "form@example.com")])
        .await
        .assert_redirect_to("https://example.com/newsletter/subscribe")
        .assert_session_has(
            "status",
            "Obrigado! Verifique sua caixa de entrada para confirmar sua inscrição.",
        );
    app.scope(async || {
        let g = EmailGroup::query().first().await?.unwrap();
        assert_eq!(g.title, "Website");
        assert_eq!(g.members().await?[0].email, "form@example.com");
        Ok::<(), laravel::Error>(())
    })
    .await
    .unwrap();

    let off = self::app(
        "form-off",
        &[("NEWSLETTER_SUBSCRIBE_FORM_ENABLED", "false")],
    );
    // Only the POST route is left: laravel-rust 0.4 answers a GET there with 404, not 405.
    off.get("/newsletter/subscribe").await.assert_status(404);
}

#[tokio::test]
async fn tracking_pixel_counts_opens() {
    let app = app("pixel", &[]);
    let id = app
        .scope(async || Ok::<_, laravel::Error>(newsletter("Pixel").await?.id))
        .await
        .unwrap();
    for _ in 0..2 {
        app.get(format!("/newsletter/track/{id}/open.gif"))
            .await
            .assert_ok()
            .assert_header("content-type", "image/gif")
            .assert_header(
                "cache-control",
                "no-store, no-cache, must-revalidate, max-age=0",
            );
    }
    app.get("/newsletter/track/999/open.gif")
        .await
        .assert_status(404);
    app.scope(async || {
        assert_eq!(Newsletter::find(id).await?.unwrap().total_views, 2);
        Ok::<(), laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn webview_shows_published_newsletters_only() {
    let app = app("webview", &[("NEWSLETTER_ROUTE_PREFIX", "/news/")]);
    app.scope(async || {
        let mut n = newsletter("Public Issue").await?;
        update!(n { published: true }).await?;
        newsletter("Hidden Issue").await?;
        Ok::<(), laravel::Error>(())
    })
    .await
    .unwrap();
    app.get("/news/public-issue")
        .await
        .assert_ok()
        .assert_see("<title>Public Issue</title>")
        .assert_see(r#"<a href="https://acme.test/post?id=1">read</a>"#);
    app.get("/news/hidden-issue").await.assert_status(404);
}

#[tokio::test]
async fn tracking_markdown_and_test_sends() {
    app("mail", &[])
        .scope(async || {
            let emails = mail::fake();
            let mut n = newsletter("Mail").await?;
            update!(n {
                send_webview_link: true,
                content_type: NewsletterContentType::Markdown.as_str().to_owned(),
                content: "# Big news\n\n[Read](https://acme.test/a#top) or [mail](mailto:x@y.z)"
                    .to_owned(),
            })
            .await?;

            let tracked = inject_tracking(&n.content, &n);
            assert!(tracked.contains(&format!(
                r#"<img src="https://example.com/newsletter/track/{}/open.gif" width="1" height="1""#,
                n.id
            )));
            assert_eq!(inject_tracking("  ", &n), "  ");

            send_test(&n, "me@example.com").await?;
            emails.assert_sent_where::<NewsletterMail>(|sent| {
                sent.has_to("me@example.com")
                    && sent.html().is_some_and(|h| {
                        h.contains("<h1>Big news</h1>")
                            && h.contains(
                                r#"href="https://acme.test/a?utm_source=newsletter&amp;utm_medium=email&amp;utm_campaign=weekly#top""#,
                            )
                            && h.contains(r#"href="mailto:x@y.z""#)
                            && !h.contains("/unsubscribe/")
                    })
            });
            assert!(n.attachment_urls().await?.is_empty());
            assert_eq!(
                NewsletterStatus::Sending.label(translate("pt_BR")),
                "Enviando"
            );
            assert!(NewsletterSentRecipient::query().count().await? == 0);
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();

    app("no-tracking", &[("NEWSLETTER_TRACKING_ENABLED", "false")])
        .scope(async || {
            let n = newsletter("Plain").await?;
            assert_eq!(inject_tracking(&n.content, &n), n.content);
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn finds_broken_links() {
    app("links", &[])
        .scope(async || {
            let http = client::fake()
                .with("https://ok.example.com/*", client::response().status(200))
                .with(
                    "https://moved.example.com/*",
                    client::response().status(405),
                )
                .with(
                    "https://broken.example.com/*",
                    client::response().status(404),
                )
                .with("https://timeout.example.com/*", client::failed_connection());
            let mut n = newsletter("Links").await?;
            update!(n {
                content: r#"
                    <a href="https://ok.example.com/page">ok</a>
                    <a href="https://broken.example.com/page">broken</a>
                    <a href="https://moved.example.com/page">405</a>
                    <a href="/relative">relative</a>
                    <img src="https://timeout.example.com/image.png">
                "#
                .to_owned()
            })
            .await?;
            let broken = find_broken_links(&n).await;
            let urls: Vec<&str> = broken.iter().map(|b| b.url.as_str()).collect();
            assert_eq!(
                urls,
                [
                    "https://broken.example.com/page",
                    "https://moved.example.com/page",
                    "https://timeout.example.com/image.png",
                ]
            );
            assert_eq!(broken[0].status, Some(404));
            assert!(broken[2].status.is_none() && broken[2].error.is_some());
            // HEAD x4, then GET for the 405.
            http.assert_sent_count(5);
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();
}
