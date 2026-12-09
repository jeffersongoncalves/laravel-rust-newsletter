![Laravel Rust Newsletter](banners/laravel-rust-newsletter.png)

# Laravel Rust Newsletter

[![Release](https://img.shields.io/github/v/release/jeffersongoncalves/laravel-rust-newsletter?style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-newsletter/releases)
[![Tests](https://img.shields.io/github/actions/workflow/status/jeffersongoncalves/laravel-rust-newsletter/tests.yml?branch=main&label=tests&style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-newsletter/actions/workflows/tests.yml)
[![License](https://img.shields.io/github/license/jeffersongoncalves/laravel-rust-newsletter?style=flat-square)](LICENSE.md)

Newsletters for [Laravel for Rust](https://laravel.com/rust):

- email groups with double opt-in: a subscribe form and a signed (7-day) confirm link;
- a signed (30-day) unsubscribe link in every newsletter;
- sending as a queued job batch, one job per recipient, with a delivery log (`newsletter_sent_recipients`);
- UTM tags on links and an open-tracking pixel;
- scheduling, with an hourly `newsletter:send-scheduled` command;
- a public webview page for published newsletters;
- a broken-link checker.

Rust port of [jeffersongoncalves/laravel-newsletter](https://github.com/jeffersongoncalves/laravel-newsletter).

> Laravel for Rust is in beta (0.x). This crate follows it and may break with it until 1.0.

## Installation

```toml
[dependencies]
jeffersongoncalves-laravel-rust-newsletter = "0.1"
```

```rust
Application::configure()
    .with_providers(|providers| {
        providers.add(laravel_rust_newsletter::NewsletterServiceProvider);
    })
```

The provider adds the migration (`newsletters`, `email_groups`, `email_group_members`, `newsletter_email_group`, `newsletter_sent_recipients`), the `newsletter::*` views, the routes, the command and its schedule.

Sending uses job batches, so the app needs the queue tables (`laravel::queue::tables!()` in a migration of its own, as the default app skeleton has) and a queue worker unless `QUEUE_CONNECTION=sync`.

## Configuration

| Env | Default | Meaning |
|---|---|---|
| `NEWSLETTER_ROUTE_PREFIX` | `newsletter` | Prefix of every route |
| `NEWSLETTER_DEFAULT_EMAIL_GROUP` | `Website` | Group of form subscriptions |
| `NEWSLETTER_SUBSCRIBE_FORM_ENABLED` | `true` | Serve `GET /{prefix}/subscribe` |
| `NEWSLETTER_SCHEDULE_ENABLED` | `true` | Run `newsletter:send-scheduled` hourly |
| `NEWSLETTER_TRACKING_ENABLED` | `true` | UTM tags and the open pixel |
| `NEWSLETTER_LOCALE` | `APP_LOCALE`, else `en` | Texts of pages and mails (`en`, `pt_BR`) |
| `NEWSLETTER_ATTACHMENTS_DISK` | `public` | Disk of `Newsletter::attachments` |

## Routes

All in the `web` group, under the prefix:

| Route | |
|---|---|
| `GET subscribe` | The subscribe form |
| `POST subscribe` | `email` (+ optional `group`), 6 a minute; redirects back with a `status` flash |
| `GET confirm/{member}` | Signed: confirms the subscription |
| `GET unsubscribe/{member}` | Signed: unsubscribes |
| `GET track/{newsletter}/open.gif` | Counts an open, answers a 1x1 GIF |
| `GET {route}` | Webview of the published newsletter with that `route` |

## Usage

```rust
use laravel::model::create;
use laravel_rust_newsletter::{EmailGroup, Newsletter};

// Subscribe (queues the confirmation mail); the member confirms through the link.
laravel_rust_newsletter::subscribe("ada@example.com", Some("Weekly Digest")).await?;

let mut newsletter = create!(Newsletter {
    subject: "Issue #1".to_owned(),
    sender_name: Some("Acme".to_owned()),
    sender_email: "news@acme.test".to_owned(),
    content: "# Hello\n\n[Read more](https://acme.test/post)".to_owned(),
    content_type: "markdown".to_owned(), // rich_text (default), markdown or html
    route: Some("issue-1".to_owned()),
    utm_campaign: Some("issue-1".to_owned()),
    scheduled_at: None,
    sent_at: None,
    attachments: None,
})
.await?;
let group = EmailGroup::find_or_create_titled("Weekly Digest").await?;
newsletter.attach_email_group(&group).await?;

laravel_rust_newsletter::send_test(&newsletter, "me@acme.test").await?; // one mail, nothing logged
laravel_rust_newsletter::send(&mut newsletter).await?;                   // or schedule(&mut newsletter, at)
let broken = laravel_rust_newsletter::find_broken_links(&newsletter).await;
```

`send` queues one `SendNewsletterEmailJob` per confirmed, still subscribed member of the newsletter's groups who hasn't received it yet, and marks the newsletter `sent` when the batch finishes. A failed delivery is logged as `failed` (and retried by the next `send`).

`send` returns a `422` error, as PHP throws `InvalidArgumentException`, when the newsletter was already sent, its `sender_email` is invalid, or nobody is pending.

Events (plain structs for `laravel::event` listeners): `EmailGroupMemberSubscribed`, `EmailGroupMemberConfirmed`, `EmailGroupMemberUnsubscribed`, `NewsletterScheduled`, `NewsletterSent`.

Views can be overridden in `resources/views/vendor/newsletter/` (`subscribe`, `confirmed`, `unsubscribed`, `webview`, `mail/raw`, `mail/markdown`, `mail/confirm-subscription`).

## Differences from PHP

- Attachments: spatie/laravel-medialibrary is replaced by an `attachments` JSON column of storage paths; `Newsletter::attachment_urls()` gives their URLs on `NEWSLETTER_ATTACHMENTS_DISK`. As in PHP, they aren't attached to the mails.
- Markdown is rendered with pulldown-cmark before tracking, so Markdown links get the UTM tags too. Mails have an HTML body only.
- Link parsing (UTM, broken links) uses a regex over `<a href>`/`<img src>` instead of DOMDocument.
- `send_scheduled` reports a newsletter it can't send and goes on with the others.
- Translations are built in (`en`, `pt_BR`), chosen by `NEWSLETTER_LOCALE`.

## Testing

```bash
cargo test
```

## License

The MIT License (MIT). See [LICENSE](LICENSE.md).
