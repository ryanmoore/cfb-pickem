//! Cloudflare Worker adapter: the shared API from `pickem-core` over D1, with
//! identity from Cloudflare Access and a nightly backup to S3.

mod backup;
mod d1;
mod feed;
mod identity;

use std::sync::atomic::{AtomicBool, Ordering};

use jiff::Timestamp;
use pickem_core::api::{route, Identity, Reply, Request as ApiRequest};
use pickem_core::backup::truncate;
use pickem_core::results_feed::{refresh, Trigger};
use pickem_core::Storage;
use worker::{
    console_error, console_log, event, Context, Date, Env, Headers, Request, Response, Result, ScheduleContext,
    ScheduledEvent,
};

fn now() -> Timestamp {
    Timestamp::from_millisecond(Date::now().as_millis() as i64).expect("in range")
}

fn json_response(reply: Reply) -> Result<Response> {
    let headers = Headers::new();
    headers.set("Content-Type", "application/json")?;
    headers.set("X-Robots-Tag", "noindex")?;
    Ok(Response::from_bytes(reply.body.into_bytes())?
        .with_headers(headers)
        .with_status(reply.status))
}

/// The cron trigger in wrangler.toml that polls for results; any other is the backup's.
const RESULTS_CRON: &str = "*/15 * * * *";

/// The results feed, or none while its URL or key secret is unset, which turns
/// the scheduled polls and the refresh button into no-ops. Said once per isolate.
fn results_feed(env: &Env) -> Option<feed::HttpFeed> {
    static SAID: AtomicBool = AtomicBool::new(false);
    let secret = |name| env.secret(name).ok().map(|s| s.to_string());
    let feed = secret("RESULTS_FEED_URL").zip(secret("RESULTS_FEED_KEY")).map(|(base, key)| feed::HttpFeed { base, key });
    if feed.is_none() && !SAID.swap(true, Ordering::Relaxed) {
        console_log!("RESULTS_FEED_URL or RESULTS_FEED_KEY is not set; results are not fetched");
    }
    feed
}

/// Only `/login` and `/api/*` reach the Worker; everything else is served by
/// the assets binding before any code runs.
#[event(fetch)]
async fn fetch(mut req: Request, env: Env, _ctx: Context) -> Result<Response> {
    let url = req.url()?;
    if url.path() == "/login" {
        let headers = Headers::new();
        headers.set("Location", "/")?;
        headers.set("X-Robots-Tag", "noindex")?;
        return Ok(Response::empty()?.with_headers(headers).with_status(302));
    }

    let now = now();
    let team_domain = env.var("ACCESS_TEAM_DOMAIN")?.to_string();
    let aud = env.var("ACCESS_AUD")?.to_string();
    let automation_client_id = env.var("AUTOMATION_CLIENT_ID").ok().map(|v| v.to_string());
    let subject = identity::caller_subject(
        &req,
        &identity::Access { team_domain: &team_domain, aud: &aud },
        now,
    )
    .await;
    let identity = subject.as_ref().map_or(Identity::Anonymous, |s| Identity::from_subject(s, automation_client_id.as_deref()));
    let key = env.secret("EMAIL_HASH_KEY")?.to_string();
    let storage = d1::D1Storage(env.d1("DB")?);
    let host = url.host_str().map(|h| match url.port() {
        Some(port) => format!("{h}:{port}"),
        None => h.to_string(),
    });
    let header = |name: &str| req.headers().get(name).ok().flatten();
    let (content_type, origin) = (header("Content-Type"), header("Origin"));
    let method = req.method().to_string();
    let body = req.bytes().await?;
    let api_req = ApiRequest {
        method: &method,
        path: url.path(),
        identity,
        content_type: content_type.as_deref(),
        origin: origin.as_deref(),
        host: host.as_deref(),
        body: &body,
    };
    let feed = results_feed(&env);
    match route(&storage, feed.as_ref(), &api_req, key.as_bytes(), now).await {
        Ok(reply) => json_response(reply),
        Err(e) => {
            console_error!("storage error: {e}");
            json_response(Reply::error(500, "internal error"))
        }
    }
}

/// The outcome of a backup is recorded in D1 either way. A failed one panics so
/// the invocation shows as failed in the dashboard; returning normally would
/// make a lapsed backup look like a successful one.
#[event(scheduled)]
async fn scheduled(event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    if event.cron() == RESULTS_CRON {
        poll_results(&env).await;
        return;
    }
    let attempted = now();
    let result = backup::run(&env, attempted).await;
    let error = result.as_ref().err().map(|e| truncate(&e.to_string()));
    match env.d1("DB") {
        Ok(db) => {
            let outcome = error.as_deref().map_or_else(|| Ok(now()), Err);
            if let Err(e) = d1::D1Storage(db).record_backup(attempted, outcome).await {
                console_error!("recording the backup outcome failed: {e}");
            }
        }
        Err(e) => console_error!("recording the backup outcome failed: {e}"),
    }
    if let Some(error) = error {
        console_error!("backup failed: {error}");
        panic!("backup failed: {error}");
    }
}

/// Reads D1 and calls the feed only when a game is due; a failure is logged and the
/// next run carries on from what is stored.
async fn poll_results(env: &Env) {
    let (Some(feed), Ok(db)) = (results_feed(env), env.d1("DB")) else { return };
    match refresh(&d1::D1Storage(db), &feed, Trigger::Schedule, now()).await {
        Ok(outcome) => {
            if let Some(failure) = outcome.failure {
                console_error!("results feed failed: {failure}");
            }
        }
        Err(e) => console_error!("results poll failed: {e}"),
    }
}
