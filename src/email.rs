//! Email: sending through Cloudflare Email Service, and the queue that sends a post to its
//! blog's subscribers, worked in this process as it was in the Next.js one.
//! Jobs are claimed with `FOR UPDATE SKIP LOCKED`, so two processes, such as
//! both colours during a deploy, never send one twice.

use crate::config::MailConfig;
use crate::db::{Blog, Post};
use crate::text::{escape_html, html_to_text, truncate};
use crate::{App, AppState};
use chrono::{DateTime, Duration, Utc};
use minijinja::context;
use sqlx::FromRow;
use std::future::Future;
use uuid::Uuid;

pub struct Message<'a> {
    pub to: &'a str,
    pub subject: &'a str,
    pub text: &'a str,
    pub html: Option<&'a str>,
    pub headers: &'a [(&'a str, String)],
}

#[derive(Clone)]
pub struct Mailer {
    config: Option<MailConfig>,
    http: reqwest::Client,
}

/// `EMAIL_FROM` as Cloudflare takes it: `Name <address>` or an address alone.
#[derive(Debug, PartialEq, serde::Serialize)]
struct Sender<'a> {
    address: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
}

fn parse_sender(from: &str) -> Sender<'_> {
    let from = from.trim();
    if let Some((name, rest)) = from.split_once('<')
        && let Some(address) = rest.strip_suffix('>')
    {
        let name = name.trim().trim_matches('"').trim();
        return Sender {
            address: address.trim(),
            name: (!name.is_empty()).then_some(name),
        };
    }
    Sender {
        address: from,
        name: None,
    }
}

/// Cloudflare's answer, enveloped as every API of theirs answers.
#[derive(serde::Deserialize)]
struct Answer {
    success: bool,
    #[serde(default)]
    errors: Vec<AnswerError>,
    result: Option<Sent>,
}

#[derive(serde::Deserialize)]
struct AnswerError {
    code: i64,
    message: String,
}

#[derive(serde::Deserialize)]
struct Sent {
    #[serde(default)]
    permanent_bounces: Vec<String>,
    #[serde(default)]
    suppressed_recipients: Vec<String>,
}

impl Mailer {
    pub fn new(config: Option<MailConfig>, http: reqwest::Client) -> Self {
        Self { config, http }
    }

    /// The address emails are sent from, for telling people where to write.
    pub fn sender(&self) -> &str {
        self.config
            .as_ref()
            .map_or("", |c| parse_sender(&c.from).address)
    }

    /// Sends one email through Cloudflare Email Service, and says whether it
    /// took it. Without it set up, as in development, the email is logged
    /// instead.
    pub async fn send(&self, message: Message<'_>) -> anyhow::Result<()> {
        let Some(config) = &self.config else {
            tracing::warn!(
                to = message.to,
                subject = message.subject,
                "Email sending is not set up; not sending:\n{}",
                message.text
            );
            return Ok(());
        };
        let headers: serde_json::Map<String, serde_json::Value> = message
            .headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone().into()))
            .collect();
        let mut body = serde_json::json!({
            "from": parse_sender(&config.from),
            "to": message.to,
            "subject": message.subject,
            "text": message.text,
        });
        if let Some(html) = message.html {
            body["html"] = html.into();
        }
        if !headers.is_empty() {
            body["headers"] = headers.into();
        }
        let response = self
            .http
            .post(format!(
                "{}/accounts/{}/email/sending/send",
                config.api_url.trim_end_matches('/'),
                config.account_id
            ))
            .bearer_auth(&config.api_token)
            .json(&body)
            .send()
            .await?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        let answer: Option<Answer> = serde_json::from_str(&text).ok();
        match answer {
            Some(Answer {
                success: true,
                result,
                ..
            }) if status.is_success() => {
                // Taken, but not to be delivered: retrying would not help.
                if let Some(sent) = result
                    && !(sent.permanent_bounces.is_empty() && sent.suppressed_recipients.is_empty())
                {
                    tracing::warn!(
                        to = message.to,
                        bounced = ?sent.permanent_bounces,
                        suppressed = ?sent.suppressed_recipients,
                        "Cloudflare did not deliver the email"
                    );
                }
                Ok(())
            }
            Some(answer) => {
                let errors: Vec<String> = answer
                    .errors
                    .iter()
                    .map(|e| format!("{} {}", e.code, e.message))
                    .collect();
                anyhow::bail!("Cloudflare answered {status}: {}", errors.join(", "))
            }
            None => anyhow::bail!("Cloudflare answered {status}: {text}"),
        }
    }
}

pub fn subscription_confirm_url(app: &App, token: &str) -> String {
    app.config
        .url(&format!("/subscribe/confirm?token={}", encode(token)))
}

pub fn unsubscribe_url(app: &App, token: &str) -> String {
    app.config
        .url(&format!("/unsubscribe?token={}", encode(token)))
}

/// For `List-Unsubscribe`: mail clients POST to it to unsubscribe in one
/// click.
pub fn one_click_unsubscribe_url(app: &App, token: &str) -> String {
    app.config
        .url(&format!("/api/unsubscribe?token={}", encode(token)))
}

pub fn encode(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// Asks the address's owner to confirm, so that no one can subscribe others.
pub async fn send_subscription_confirmation(
    app: &App,
    email: &str,
    token: &str,
    blog_name: &str,
) -> anyhow::Result<()> {
    let confirm_url = subscription_confirm_url(app, token);
    let text = format!(
        "{blog_name} 블로그의 메일링 리스트 구독을 요청하셨습니다.\n\n아래 링크에서 구독을 확인해 주세요:\n{confirm_url}\n\n직접 요청하지 않으셨다면 이 메일을 무시하세요. 확인하지 않으면 구독되지 않습니다."
    );
    let html = format!(
        "<p><strong>{}</strong> 블로그의 메일링 리스트 구독을 요청하셨습니다.</p>\n<p><a href=\"{}\">구독 확인하기</a></p>\n<p>직접 요청하지 않으셨다면 이 메일을 무시하세요. 확인하지 않으면 구독되지 않습니다.</p>",
        escape_html(blog_name),
        escape_html(&confirm_url)
    );
    app.mailer
        .send(Message {
            to: email,
            subject: &format!("[{blog_name}] 구독을 확인해 주세요"),
            text: &text,
            html: Some(&html),
            headers: &[],
        })
        .await
}

/// Queues the post for every confirmed subscriber, once: the post is marked
/// sent in the same transaction, so two requests at once do not both queue
/// it.
pub async fn queue_post_notification(
    app: &App,
    blog_id: Uuid,
    post_id: Uuid,
) -> anyhow::Result<Result<String, String>> {
    let Some(_post) = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM post WHERE id = $1 AND blog_id = $2
         AND published IS NOT NULL AND deleted IS NULL",
    )
    .bind(post_id)
    .bind(blog_id)
    .fetch_optional(&app.db)
    .await?
    else {
        return Ok(Err("게시글을 찾을 수 없습니다.".to_owned()));
    };
    let subscribers: Vec<(String, String)> = sqlx::query_as(
        "SELECT email, unsubscribe_token FROM mailing_list_subscription
         WHERE blog_id = $1 AND confirmed_at IS NOT NULL",
    )
    .bind(blog_id)
    .fetch_all(&app.db)
    .await?;
    if subscribers.is_empty() {
        return Ok(Err("구독자가 없습니다.".to_owned()));
    }
    let mut tx = app.db.begin().await?;
    let claimed =
        sqlx::query("UPDATE post SET email_sent = now() WHERE id = $1 AND email_sent IS NULL")
            .bind(post_id)
            .execute(&mut *tx)
            .await?;
    if claimed.rows_affected() == 0 {
        return Ok(Err("이미 이메일이 발송되었습니다.".to_owned()));
    }
    for (email, token) in &subscribers {
        sqlx::query(
            "INSERT INTO email_queue (id, blog_id, post_id, subscriber_email, unsubscribe_token,
               type, status, retry_count, max_retries, created_at, scheduled_for)
             VALUES ($1, $2, $3, $4, $5, 'post-notification', 'pending', 0, 3, now(), now())",
        )
        .bind(Uuid::new_v4())
        .bind(blog_id)
        .bind(post_id)
        .bind(email)
        .bind(token)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Ok(format!(
        "{}개의 이메일 작업이 큐에 추가되었습니다.",
        subscribers.len()
    )))
}

#[derive(Clone, Debug, FromRow)]
struct Job {
    id: Uuid,
    blog_id: Uuid,
    post_id: Uuid,
    subscriber_email: String,
    unsubscribe_token: String,
    #[sqlx(rename = "type")]
    kind: String,
    retry_count: i32,
    max_retries: i32,
    sent_at: Option<DateTime<Utc>>,
}

const JOB_COLUMNS: &str = "id, blog_id, post_id, subscriber_email, unsubscribe_token, type, retry_count, max_retries, sent_at";
const RETRY_DELAY: Duration = Duration::minutes(1);

async fn dequeue(app: &App) -> sqlx::Result<Option<Job>> {
    let mut tx = app.db.begin().await?;
    let job: Option<Job> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {JOB_COLUMNS} FROM email_queue
         WHERE status = 'pending' AND scheduled_for < now()
         ORDER BY created_at LIMIT 1 FOR UPDATE SKIP LOCKED"
    )))
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(job) = &job {
        // scheduled_for becomes when processing started, which
        // recover_stuck_jobs goes by.
        sqlx::query(
            "UPDATE email_queue SET status = 'processing', scheduled_for = now() WHERE id = $1",
        )
        .bind(job.id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(job)
}

async fn retry(app: &App, job: &Job, error: &str) -> sqlx::Result<()> {
    if job.retry_count >= job.max_retries {
        tracing::error!(
            "email job {} exceeded max retries, marking as failed",
            job.id
        );
        sqlx::query(
            "UPDATE email_queue SET status = 'failed', processed_at = now(), error_message = $2 WHERE id = $1",
        )
        .bind(job.id)
        .bind(format!("Exceeded max retries ({}): {error}", job.max_retries))
        .execute(&app.db)
        .await?;
        return Ok(());
    }
    let retry_count = job.retry_count + 1;
    let delay = RETRY_DELAY * 2_i32.pow((retry_count - 1) as u32);
    sqlx::query(
        "UPDATE email_queue SET status = 'pending', retry_count = $2, scheduled_for = $3, error_message = $4 WHERE id = $1",
    )
    .bind(job.id)
    .bind(retry_count)
    .bind(Utc::now() + delay)
    .bind(error)
    .execute(&app.db)
    .await?;
    Ok(())
}

/// Jobs left processing for five minutes, by a process that stopped while
/// sending them, go back in the queue.
async fn recover_stuck_jobs(app: &App) -> sqlx::Result<()> {
    let stuck: Vec<Job> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {JOB_COLUMNS} FROM email_queue
         WHERE status = 'processing' AND scheduled_for < now() - interval '5 minutes'"
    )))
    .fetch_all(&app.db)
    .await?;
    for job in stuck {
        tracing::info!("recovering stuck email job {}", job.id);
        retry(app, &job, "stuck in processing").await?;
    }
    Ok(())
}

async fn send_post_notification(app: &App, job: &Job) -> anyhow::Result<()> {
    // A retry after the send went through, when recording it failed.
    if job.sent_at.is_some() {
        return Ok(());
    }
    // Unsubscribed since the job was queued.
    let confirmed: Option<Option<DateTime<Utc>>> = sqlx::query_scalar(
        "SELECT confirmed_at FROM mailing_list_subscription WHERE unsubscribe_token = $1",
    )
    .bind(&job.unsubscribe_token)
    .fetch_optional(&app.db)
    .await?;
    if !matches!(confirmed, Some(Some(_))) {
        return Ok(());
    }
    let post = crate::db::published_post(&app.db, job.post_id)
        .await?
        .filter(|post| post.blog_id == job.blog_id)
        .ok_or_else(|| anyhow::anyhow!("게시글을 찾을 수 없습니다."))?;
    let blog = crate::db::blog_by_id(&app.db, job.blog_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("블로그를 찾을 수 없습니다."))?;
    let (text, html) = post_notification(app, &blog, &post, job.id, &job.unsubscribe_token)?;
    let blog_name = blog.display_name();
    // One-click unsubscribe in mail clients, which Gmail and Yahoo expect
    // from bulk senders. Cloudflare refuses the whole email for a URL that
    // is not https, as a development site's is.
    let one_click = one_click_unsubscribe_url(app, &job.unsubscribe_token);
    let headers = if one_click.starts_with("https://") {
        vec![
            ("List-Unsubscribe", format!("<{one_click}>")),
            (
                "List-Unsubscribe-Post",
                "List-Unsubscribe=One-Click".to_owned(),
            ),
        ]
    } else {
        Vec::new()
    };
    app.mailer
        .send(Message {
            to: &job.subscriber_email,
            subject: &format!("[{blog_name}] {}", post.title.clone().unwrap_or_default()),
            text: &text,
            html: Some(&html),
            headers: &headers,
        })
        .await?;
    sqlx::query("UPDATE email_queue SET sent_at = now() WHERE id = $1")
        .bind(job.id)
        .execute(&app.db)
        .await?;
    tracing::info!("email sent to {}", job.subscriber_email);
    Ok(())
}

/// The email for a post, as text and as HTML.
fn post_notification(
    app: &App,
    blog: &Blog,
    post: &Post,
    job_id: Uuid,
    token: &str,
) -> anyhow::Result<(String, String)> {
    let blog_name = blog.display_name();
    let post_url = app.config.url(&format!("/@{}/{}", blog.slug, post.id));
    // Not through the click tracker, which would count unsubscribing as a
    // click on the post.
    let unsubscribe = unsubscribe_url(app, token);
    let tracked_url = app.config.url(&format!(
        "/api/email-click?id={job_id}&url={}",
        encode(&post_url)
    ));
    let content = html_to_text(post.content.as_deref().unwrap_or_default());
    let title = post.title.clone().unwrap_or_default();
    let text = format!(
        "새로운 글이 게시되었습니다.\n\n제목: {title}\n블로그: {blog_name}\n\n{}\n\n전체 글 보기: {post_url}\n\n---\n이 메일은 {blog_name} 블로그의 메일링 리스트에 구독하여 발송되었습니다.\n구독해지: {unsubscribe}",
        truncate(&content, 200)
    );
    let html = app
        .templates
        .get_template("email/post.html")?
        .render(context! {
            title,
            blog_name,
            excerpt => truncate(&content, 300),
            post_url => tracked_url,
            unsubscribe_url => unsubscribe,
            open_pixel => app.config.url(&format!("/api/email-open?id={job_id}")),
        })?;
    Ok((text, html))
}

/// Works the queue until `stop`, finishing the job in hand first.
pub async fn run_worker(app: AppState, stop: impl Future<Output = ()>) {
    tracing::info!("starting the email worker");
    if let Err(error) = recover_stuck_jobs(&app).await {
        tracing::error!("recovering stuck email jobs: {error}");
    }
    tokio::pin!(stop);
    loop {
        let job = tokio::select! {
            () = &mut stop => break,
            job = dequeue(&app) => job,
        };
        match job {
            Ok(Some(job)) => {
                tracing::info!(
                    "processing email job {} (attempt {}/{})",
                    job.id,
                    job.retry_count + 1,
                    job.max_retries + 1
                );
                let result = match job.kind.as_str() {
                    "post-notification" => send_post_notification(&app, &job).await,
                    other => Err(anyhow::anyhow!("unknown job type: {other}")),
                };
                let recorded = match result {
                    Ok(()) => sqlx::query(
                        "UPDATE email_queue SET status = 'completed', processed_at = now() WHERE id = $1",
                    )
                    .bind(job.id)
                    .execute(&app.db)
                    .await
                    .map(drop),
                    Err(error) => {
                        tracing::error!("email job {} failed: {error:#}", job.id);
                        retry(&app, &job, &format!("{error:#}")).await
                    }
                };
                if let Err(error) = recorded {
                    tracing::error!("recording email job {}: {error}", job.id);
                }
            }
            Ok(None) => {
                tokio::select! {
                    () = &mut stop => break,
                    () = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                }
            }
            Err(error) => {
                tracing::error!("email queue: {error}");
                tokio::select! {
                    () = &mut stop => break,
                    () = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                }
            }
        }
    }
    tracing::info!("email worker stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn senders_split_into_name_and_address() {
        assert_eq!(
            parse_sender("타이포 블루 <noreply@typo.blue>"),
            Sender {
                address: "noreply@typo.blue",
                name: Some("타이포 블루")
            }
        );
        assert_eq!(
            parse_sender("\"Typo\" <a@b.c>"),
            Sender {
                address: "a@b.c",
                name: Some("Typo")
            }
        );
        assert_eq!(
            parse_sender("a@b.c"),
            Sender {
                address: "a@b.c",
                name: None
            }
        );
    }
}
